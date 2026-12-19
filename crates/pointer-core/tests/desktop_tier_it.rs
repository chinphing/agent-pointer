//! 走**应用真实配置路径**验证 desktop 档位：`resolve_session_env_for_current`
//! → `acquire_docker` → 容器镜像 / DISPLAY / 桌面工具。
//!
//! ```bash
//! cargo test -p pointer-core --test desktop_tier_it -- --ignored --test-threads=1
//! ```

use pointer_core::env::provider::{Backend, ProviderConfig, Tier};
use pointer_core::env::session_env::resolve_session_env;
use pointer_core::env::{EnvKind, Environment, ExecOptions};

fn docker_available() -> bool {
    std::process::Command::new("docker")
        .arg("info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// 用例专属的用户 id：同一前缀在**本进程内**恒定，不同用例 / 不同进程各不相同。
///
/// 沙箱容器按用户命名（`pointer-sbx-u-{user_key}`）。用例之间共用写死的 id 时会
/// 通过**真实 docker** 互相污染：一个用例建出的容器会让另一个用例的「容器不存在 /
/// 收养」断言失败，清理时还会删掉别人正在用的容器（并行跑尤其明显），也会撞上
/// 开发机上残留的旧容器。进程 id + 进程级随机盐保证每个用例独占一个容器名。
fn test_user(prefix: &str) -> String {
    use std::sync::OnceLock;
    static SALT: OnceLock<String> = OnceLock::new();
    let salt = SALT.get_or_init(|| uuid::Uuid::new_v4().simple().to_string());
    format!("{prefix}-{}-{salt}", std::process::id())
}

/// 该用户 id 对应的容器名（与生产同源：登录用户共用一个容器）。清理 / inspect
/// 必须用它——写死会话名会漏删，真实名字是 `pointer-sbx-u-{user_key}`。
fn container_for(user: &str, conversation: &str) -> String {
    pointer_core::env::docker::DockerSpec::container_name_for_identity(user, conversation)
}

/// 删掉本用例自己的容器（不留下测试容器给下一个用例 / 下一轮跑）。
fn remove_container(name: &str) {
    let _ = std::process::Command::new("docker")
        .args(["rm", "-f", name])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// §7.3 曾经记着"沙箱档位不支持交互式终端"——那个门禁早就拆了（两个后端都实现了
/// `pty_open`），但一直没测过。这条在真容器里验证：终端开在沙箱内、是真 tty、
/// resize 生效。
#[test]
#[ignore = "需要本机 docker"]
fn console_pty_opens_inside_the_container() {
    pointer_core::deployment_mode::init_from_env();

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }

    let cfg = ProviderConfig {
        tier: Some(Tier::Desktop),
        backend: Some(Backend::Docker),
        admin_tier: Default::default(),
        sandbox_url: None,
        volume_host_path: None,
        template: Some("pointer-sandbox-desktop:latest".to_string()),
        admins: Vec::new(),
        accounts: Default::default(),
        tier_backends: Default::default(),
        platform: true,
    };
    // 容器工作区只接受**容器内**路径（`~/.pointer/workspaces/...`），宿主临时目录会被拒绝。
    // 走默认工作区（`None`）：`workspace_root()` 就是容器的 `spec.workdir`
    // （`~/.pointer/workspaces/default`），下面 `PWD=` 的期望值仍由它算出，断言不变。
    let user = test_user("it-console-pty");
    let env = resolve_session_env(&cfg, "it-console-pty", &user, None)
        .expect("resolve")
        .expect("docker 后端应返回环境");

    let mut spec = pointer_core::env::PtySpec::new(vec!["/bin/bash".to_string(), "-l".to_string()]);
    spec.cols = 100;
    spec.rows = 30;
    spec.cwd = Some(env.workspace_root().to_path_buf());
    let pty = env.pty_open(spec).expect("容器里应能开交互式终端");

    // 读线程 + 超时：阻塞读会把测试挂死（第一次写这条用例就踩了，跑了 10 分钟）。
    let mut reader = pty.take_reader().expect("reader");
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(count) => {
                    if tx
                        .send(String::from_utf8_lossy(&buf[..count]).into_owned())
                        .is_err()
                    {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    let drain = |needle: &str, secs: u64| -> String {
        let mut sink = String::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
        while std::time::Instant::now() < deadline {
            match rx.recv_timeout(std::time::Duration::from_millis(500)) {
                Ok(chunk) => {
                    sink.push_str(&chunk);
                    if sink.contains(needle) {
                        break;
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        sink
    };

    pty.write(b"stty size; echo PWD=$(pwd); echo PTY_OK_$((6*7))\n")
        .expect("write");
    let sink = drain("PTY_OK_42", 30);

    assert!(sink.contains("PTY_OK_42"), "没看到命令输出：{sink}");
    // 真 tty：`stty size` 能读出行列（管道会报 Inappropriate ioctl）。
    assert!(sink.contains("30 100"), "stty size 应为 `30 100`：{sink}");
    // 落在沙箱工作区，不是宿主目录。
    assert!(
        sink.contains(&format!("PWD={}", env.workspace_root().display())),
        "pwd 应为沙箱工作区：{sink}"
    );

    // resize 必须传到**容器内**的 tty：只改宿主 pty 的话，容器里 `stty size`
    // 仍是旧值，vim/htop 会按错的行列渲染。
    pty.resize(120, 40).expect("resize");
    pty.write(b"stty size\n").expect("write after resize");
    let after = drain("40 120", 15);
    assert!(after.contains("40 120"), "resize 未传到容器内 tty：{after}");

    remove_container(&container_for(&user, "it-console-pty"));
}

#[test]
#[ignore = "需要本机 docker"]
fn desktop_tier_through_provider_config() {
    pointer_core::deployment_mode::init_from_env();

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }

    let cfg = ProviderConfig {
        tier: Some(Tier::Desktop),
        backend: Some(Backend::Docker),
        admin_tier: Default::default(),
        sandbox_url: None,
        volume_host_path: None,
        template: Some("pointer-sandbox-desktop:latest".to_string()),
        admins: Vec::new(),
        accounts: Default::default(),
        tier_backends: Default::default(),
        platform: true,
    };

    // 容器工作区只接受**容器内**路径（`~/.pointer/workspaces/...`），宿主临时目录会被拒绝。
    // 这条验的是档位 / DISPLAY / 镜像里的工具，与选哪个工作区无关，走默认工作区。
    let user = test_user("it-container-tier");
    let env = resolve_session_env(&cfg, "it-container-tier", &user, None)
        .expect("resolve")
        .expect("docker 后端应返回环境");

    assert_eq!(env.kind(), EnvKind::Desktop);
    assert!(env.capabilities().desktop);

    let out = env
        .exec(
            &[
                "/bin/sh".into(),
                "-c".into(),
                "echo DISPLAY=$DISPLAY; xdpyinfo | head -2; node -v; python3 -V".into(),
            ],
            ExecOptions::new(),
        )
        .expect("exec");
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status, 0, "stderr={}", String::from_utf8_lossy(&out.stderr));
    assert!(text.contains("DISPLAY=:99"), "应注入 DISPLAY：{text}");
    assert!(text.contains("name of display"), "X 服务应可用：{text}");
    // node 已按需求从镜像里移除（headless/desktop 都不装），只校验 python。
    assert!(text.contains("Python 3.12"), "python 应为 3.12：{text}");

    // 清理：不留下测试容器。
    remove_container(&container_for(&user, "it-container-tier"));
}

/// envd 的 Process 与 `/files` 都必须以镜像里的 pointer(1000) 执行。
///
/// 回归：root 身份跑 agent-browser/终端会在 `/home/pointer` 留下 root-owned
/// 文件；desktop 档位 Chrome 降权到 pointer 后无法创建 `SingletonLock`，
/// 报 `Permission denied (13)` 并退出 21。
#[test]
#[ignore = "需要本机 docker"]
fn envd_process_and_files_run_as_pointer() {
    pointer_core::deployment_mode::init_from_env();

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }

    let cfg = ProviderConfig {
        tier: Some(Tier::Desktop),
        backend: Some(Backend::Docker),
        admin_tier: Default::default(),
        sandbox_url: None,
        volume_host_path: None,
        template: Some("pointer-sandbox-desktop:latest".to_string()),
        admins: Vec::new(),
        accounts: Default::default(),
        tier_backends: Default::default(),
        platform: true,
    };
    let user = test_user("it-envd-user");
    let env = resolve_session_env(&cfg, "it-envd-user", &user, None)
        .expect("resolve")
        .expect("docker 后端应返回环境");

    let out = env
        .exec(&["id".into(), "-u".into()], ExecOptions::new())
        .expect("id -u");
    assert_eq!(out.status, 0, "stderr={}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "1000",
        "envd Process 应以 pointer(1000) 运行"
    );

    let out = env
        .exec(
            &[
                "/bin/sh".into(),
                "-c".into(),
                "mkdir -p /home/pointer/.config/chromium && touch /home/pointer/.config/chromium/SingletonLock && stat -c '%U %G' /home/pointer/.config/chromium/SingletonLock".into(),
            ],
            ExecOptions::new(),
        )
        .expect("profile lock");
    assert_eq!(out.status, 0, "stderr={}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "pointer pointer",
        "profile 文件应归 pointer 所有"
    );

    // `/files` 也必须带 pointer 用户，而不是默认 root。
    let probe = env.workspace_root().join("envd-user-test.txt");
    env.write_file(&probe, b"pointer").expect("write_file");
    let out = env
        .exec(
            &[
                "stat".into(),
                "-c".into(),
                "%U %G".into(),
                probe.display().to_string(),
            ],
            ExecOptions::new(),
        )
        .expect("stat");
    assert_eq!(out.status, 0, "stderr={}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "pointer pointer",
        "/files 写入的文件应归 pointer 所有"
    );

    let out = env
        .exec(&["sudo".into(), "-n".into(), "true".into()], ExecOptions::new())
        .expect("sudo");
    assert_eq!(
        out.status, 0,
        "pointer 仍需保留 sudo：{}",
        String::from_utf8_lossy(&out.stderr)
    );

    remove_container(&container_for(&user, "it-envd-user"));
}

/// 应用重启后缓存为空时，必须能"收养"已在跑的容器，而不是当作没有桌面。
///
/// 回归：`desktop_env` 只查缓存，重启后返回 None，面板接管入口消失，
/// 要等会话再跑一次工具才恢复。
#[test]
#[ignore = "需要本机 docker"]
fn adopt_existing_container_after_cache_loss() {
    pointer_core::deployment_mode::init_from_env();

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }

    let cfg = ProviderConfig {
        admin_tier: Default::default(),
        tier: Some(Tier::Desktop),
        backend: Some(Backend::Docker),
        sandbox_url: None,
        volume_host_path: None,
        template: Some("pointer-sandbox-desktop:latest".to_string()),
        admins: Vec::new(),
        accounts: Default::default(),
        tier_backends: Default::default(),
        platform: true,
    };
    // 先按正常路径建出容器。
    //
    // 建与收养必须传**同一个**工作区：容器指纹包含 workdir，两次传不一样的值会被判成
    // 陈旧容器而重建，这条用例就测不到「收养」了。两边都是 `None`（默认工作区）——
    // 容器工作区只接受容器内路径，宿主临时目录会被拒绝。
    let user = test_user("it-adopt");
    resolve_session_env(&cfg, "it-adopt", &user, None)
        .expect("resolve")
        .expect("docker 后端应返回环境");

    // 模拟应用重启：缓存里没有这个会话，只能靠收养。
    let adopted = pointer_core::env::session_env::adopt_docker_env(&cfg, "it-adopt", &user, None)
        .expect("应能收养已在运行的容器");

    assert_eq!(adopted.kind(), EnvKind::Desktop);
    let endpoint = adopted.desktop_endpoint().expect("收养后应有桌面入口");
    assert!(
        endpoint.ws_url.is_some(),
        "收养后的端点应带 ws 地址：{endpoint:?}"
    );

    remove_container(&container_for(&user, "it-adopt"));
}

/// 容器在应用不知情的情况下消失（清理脚本 / `docker system prune` / 手动
/// `docker rm` / 宿主重启）后，下一次取环境必须**重建**，而不是继续打向已删除
/// 的容器。
///
/// 回归：`acquire_docker` 只查缓存、不校验存在性，容器一丢这个会话就永远回不来
/// ——每条命令、每次截图都报 `No such container`，直到缓存空闲过期或重启应用。
#[test]
#[ignore = "需要本机 docker"]
fn lost_container_is_recreated_on_next_use() {
    pointer_core::deployment_mode::init_from_env();

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }

    fn container_exists(name: &str) -> bool {
        std::process::Command::new("docker")
            .args(["inspect", "-f", "{{.Id}}", name])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    let cfg = ProviderConfig {
        admin_tier: Default::default(),
        tier: Some(Tier::Desktop),
        backend: Some(Backend::Docker),
        sandbox_url: None,
        volume_host_path: None,
        template: Some("pointer-sandbox-desktop:latest".to_string()),
        admins: Vec::new(),
        accounts: Default::default(),
        tier_backends: Default::default(),
        platform: true,
    };
    let conv = "it-lost";
    let user = test_user("it-lost");
    let name = container_for(&user, conv);

    // 两次解析必须用同一个工作区（`None` = 默认工作区）：容器指纹包含 workdir，值不同
    // 会被判成陈旧而重建，就测不出「容器丢了才重建」了。容器工作区只接受容器内路径，
    // 宿主临时目录会被拒绝。
    // 1. 正常路径建出容器。
    let first = resolve_session_env(&cfg, conv, &user, None)
        .expect("resolve")
        .expect("docker 后端应返回环境");
    assert_eq!(first.kind(), EnvKind::Desktop);
    assert!(container_exists(&name), "首次应建出容器 {name}");

    // 2. 应用之外把它删掉。
    let removed = std::process::Command::new("docker")
        .args(["rm", "-f", name.as_str()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("docker rm");
    assert!(removed.success(), "删除容器应成功");
    assert!(!container_exists(&name), "容器应已不存在");

    // 3. 再用一次：必须重建并真能执行命令。
    let second = resolve_session_env(&cfg, conv, &user, None)
        .expect("resolve again")
        .expect("容器丢失后应重建环境");
    assert_eq!(second.kind(), EnvKind::Desktop);
    assert!(container_exists(&name), "容器丢失后应重建");
    let out = second
        .exec(
            &["/bin/sh".into(), "-c".into(), "echo alive".into()],
            ExecOptions::new(),
        )
        .expect("重建后应能执行命令");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("alive"),
        "重建后命令应真的跑在容器里"
    );

    remove_container(&name);
}

/// 容器还在、但规格变了（换镜像 / 改配额 / 升版本）时，收养只返回 None，
/// 不重建、不删除容器；面板轮询不能把其他会话正在用的容器换掉。
#[test]
#[ignore = "需要本机 docker"]
fn stale_container_is_not_recreated_on_adopt() {
    pointer_core::deployment_mode::init_from_env();

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }

    let cfg = ProviderConfig {
        admin_tier: Default::default(),
        tier: Some(Tier::Desktop),
        backend: Some(Backend::Docker),
        sandbox_url: None,
        volume_host_path: None,
        template: Some("pointer-sandbox-desktop:latest".to_string()),
        admins: Vec::new(),
        accounts: Default::default(),
        tier_backends: Default::default(),
        platform: true,
    };
    // 工作区传 `None`（默认工作区）：容器工作区只接受容器内路径，宿主临时目录会被
    // 拒绝；这条验的是「指纹不符 → 重建」，与选哪个工作区无关。
    let user = test_user("it-stale");
    let name = container_for(&user, "it-stale");

    // 造一个同名容器，但指纹是假的（模拟升级前的旧容器）。
    let _ = std::process::Command::new("docker")
        .args(["rm", "-f", name.as_str()])
        .output();
    let started = std::process::Command::new("docker")
        .args([
            "run",
            "-d",
            "--name",
            name.as_str(),
            "--label",
            "pointer.spec=stale-fingerprint",
            "pointer-sandbox-desktop:latest",
            "sleep",
            "infinity",
        ])
        .output()
        .expect("docker run");
    assert!(started.status.success(), "准备陈旧容器失败");

    assert!(
        pointer_core::env::session_env::adopt_docker_env(&cfg, "it-stale", &user, None).is_none(),
        "陈旧容器不应在收养路径被重建"
    );

    let label = std::process::Command::new("docker")
        .args([
            "inspect",
            "-f",
            "{{index .Config.Labels \"pointer.spec\"}}",
            name.as_str(),
        ])
        .output()
        .expect("inspect");
    let label = String::from_utf8_lossy(&label.stdout).trim().to_string();
    assert_eq!(
        label, "stale-fingerprint",
        "收养路径不应改动陈旧容器：{label}"
    );

    remove_container(&name);
}

/// 桌面入口返回的密码必须等于容器里实际生效的密码。
///
/// 密码在 docker run 时注入、容器建好就定死；复用容器时如果重新随机一个，
/// 接管会直接 `password check failed`（应用重启后必然踩到）。
#[test]
#[ignore = "需要本机 docker"]
fn desktop_password_matches_container_env() {
    pointer_core::deployment_mode::init_from_env();

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }

    let cfg = ProviderConfig {
        admin_tier: Default::default(),
        tier: Some(Tier::Desktop),
        backend: Some(Backend::Docker),
        sandbox_url: None,
        volume_host_path: None,
        template: Some("pointer-sandbox-desktop:latest".to_string()),
        admins: Vec::new(),
        accounts: Default::default(),
        tier_backends: Default::default(),
        platform: true,
    };
    // 容器工作区只接受容器内路径，宿主临时目录会被拒绝；这条验的是密码注入与
    // 容器环境一致，与选哪个工作区无关，走默认工作区。
    let user = test_user("it-desktop-pw");
    let env = resolve_session_env(&cfg, "it-desktop-pw", &user, None)
        .expect("resolve")
        .expect("docker 后端应返回环境");

    let endpoint = env.desktop_endpoint().expect("容器档位应有桌面入口");
    let password = endpoint.password.expect("容器档位应有 VNC 密码");

    let inspect = std::process::Command::new("docker")
        .args([
            "inspect",
            "-f",
            "{{range .Config.Env}}{{println .}}{{end}}",
            container_for(&user, "it-desktop-pw").as_str(),
        ])
        .output()
        .expect("docker inspect");
    let env_text = String::from_utf8_lossy(&inspect.stdout);
    assert!(
        env_text.contains(&format!("POINTER_VNC_PASSWORD={password}")),
        "端点密码与容器实际密码不一致（接管会认证失败）：\n{env_text}"
    );

    remove_container(&container_for(&user, "it-desktop-pw"));
}

/// 容器档位的桌面入口必须给出 websockify 的 WS 地址，且端口真的在监听。
#[test]
#[ignore = "需要本机 docker"]
fn desktop_endpoint_exposes_websockify() {
    pointer_core::deployment_mode::init_from_env();

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }

    let cfg = ProviderConfig {
        admin_tier: Default::default(),
        tier: Some(Tier::Desktop),
        backend: Some(Backend::Docker),
        sandbox_url: None,
        volume_host_path: None,
        template: Some("pointer-sandbox-desktop:latest".to_string()),
        admins: Vec::new(),
        accounts: Default::default(),
        tier_backends: Default::default(),
        platform: true,
    };
    // 容器工作区只接受容器内路径，宿主临时目录会被拒绝；WS 地址 / 端口与工作区无关。
    let user = test_user("it-desktop-endpoint");
    let env = resolve_session_env(&cfg, "it-desktop-endpoint", &user, None)
        .expect("resolve")
        .expect("docker 后端应返回环境");

    let endpoint = env.desktop_endpoint().expect("容器档位应有桌面入口");
    assert!(
        endpoint.vnc_url.starts_with("vnc://127.0.0.1:"),
        "{}",
        endpoint.vnc_url
    );
    let ws = endpoint.ws_url.expect("应给出 ws 地址");
    assert!(
        ws.starts_with("ws://127.0.0.1:") && ws.ends_with("/websockify"),
        "WS 地址形态不对：{ws}"
    );

    // 等 websockify 起来：docker run -d 立刻返回，入口脚本还要 1s 左右才拉起它。
    // 不能靠 TCP 探活——docker-proxy 在端口映射声明后就接连接，里面没进程也连得上。
    let port: u16 = ws
        .trim_start_matches("ws://127.0.0.1:")
        .split('/')
        .next()
        .and_then(|p| p.parse().ok())
        .expect("解析 WS 端口");
    let mut running = false;
    for _ in 0..40 {
        let ps = env
            .exec(
                &[
                    "/bin/sh".into(),
                    "-c".into(),
                    "pgrep -af websockify | head -1".into(),
                ],
                ExecOptions::new(),
            )
            .expect("pgrep websockify");
        if String::from_utf8_lossy(&ps.stdout).contains("websockify") {
            running = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    assert!(running, "容器里没起来 websockify");

    // 真的发一次 HTTP 请求：noVNC 的静态文件必须能取到。
    use std::io::{Read, Write};
    let mut body = String::new();
    for _ in 0..10 {
        if let Ok(mut stream) = std::net::TcpStream::connect(("127.0.0.1", port)) {
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(3)));
            let _ = stream.write_all(b"GET /vnc.html HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n");
            let mut buf = [0u8; 256];
            if let Ok(n) = stream.read(&mut buf) {
                body = String::from_utf8_lossy(&buf[..n]).to_string();
                if body.contains("200") {
                    break;
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    assert!(
        body.contains("200"),
        "6080 端口没返回 noVNC 页面：{body}"
    );

    remove_container(&container_for(&user, "it-desktop-endpoint"));
}

#[test]
#[ignore = "需要本机 docker"]
fn docker_control_drives_the_desktop() {
    pointer_core::deployment_mode::init_from_env();

    use pointer_core::agents::computer::control::{ComputerControl, SandboxControl};
    use pointer_core::agents::computer::input::actions::MouseButton;

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }

    let cfg = ProviderConfig {
        admin_tier: Default::default(),
        tier: Some(Tier::Desktop),
        backend: Some(Backend::Docker),
        sandbox_url: None,
        volume_host_path: None,
        template: Some("pointer-sandbox-desktop:latest".to_string()),
        admins: Vec::new(),
        accounts: Default::default(),
        tier_backends: Default::default(),
        platform: true,
    };
    // 容器工作区只接受容器内路径，宿主临时目录会被拒绝；鼠标/键盘/截图与工作区无关。
    let user = test_user("it-docker-control");
    let env = resolve_session_env(&cfg, "it-docker-control", &user, None)
        .expect("resolve")
        .expect("env");

    let control = SandboxControl::new(env.clone());

    let (w, h) = control.screen_size().expect("screen_size");
    assert_eq!((w, h), (1920, 1080));

    // 截图与屏幕尺寸同一像素空间。
    let shot = control.screenshot().expect("screenshot");
    assert!(shot.len() > 1000, "截图太小：{} 字节", shot.len());
    assert_eq!(&shot[..2], &[0xFF, 0xD8], "应是 JPEG 头");

    // 鼠标：移动后光标位置应跟过去。
    control.move_to(400, 300).expect("move_to");
    let (cx, cy) = control.cursor_position().expect("cursor");
    assert_eq!((cx, cy), (400, 300));

    // 点击不报错即可（空桌面上没有可点的目标）。
    control.click(MouseButton::Left, Some(500), Some(320), 1).expect("click");

    // 键盘：entrypoint 只起 openbox，桌面上没有任何窗口，也就没有窗口持有焦点。
    // 新契约下这类动作必须报错（旧实现会自己挑一个窗口——往往挑中根窗口——
    // 按键照样被丢弃却报告成功）。
    let err = control
        .press("Escape")
        .expect_err("空桌面没有焦点窗口，按键必须报错");
    let msg = format!("{err:#}");
    assert!(msg.contains("焦点"), "错误文案要说明没有焦点窗口：{msg}");
    assert!(
        control.hotkey(&["ctrl".into(), "a".into()]).is_err(),
        "没有焦点时 hotkey 不能报告成功"
    );

    remove_container(&container_for(&user, "it-docker-control"));
}

#[test]
#[ignore = "需要本机 docker"]
fn desktop_has_gui_apps_and_clipboard() {
    pointer_core::deployment_mode::init_from_env();

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }
    let cfg = ProviderConfig {
        admin_tier: Default::default(),
        tier: Some(Tier::Desktop),
        backend: Some(Backend::Docker),
        sandbox_url: None,
        volume_host_path: None,
        template: Some("pointer-sandbox-desktop:latest".to_string()),
        admins: Vec::new(),
        accounts: Default::default(),
        tier_backends: Default::default(),
        platform: true,
    };
    // 容器工作区只接受容器内路径，宿主临时目录会被拒绝；GUI 应用/剪贴板与工作区无关。
    let user = test_user("it-gui-apps");
    let env = resolve_session_env(&cfg, "it-gui-apps", &user, None)
        .expect("resolve")
        .expect("env");

    // 应用都在
    let out = env
        .exec(
            &["/bin/sh".into(), "-c".into(),
              "command -v chromium; command -v xterm; command -v xclip; command -v browser".into()],
            ExecOptions::new(),
        )
        .expect("exec");
    let text = String::from_utf8_lossy(&out.stdout);
    for app in ["chromium", "xterm", "xclip", "browser"] {
        assert!(text.contains(app), "缺少 {app}：{text}");
    }

    // 浏览器能起来并且窗口出现在 X 里
    env.exec(
        &["/bin/sh".into(), "-c".into(),
          "DISPLAY=:99 browser about:blank >/tmp/browser.log 2>&1 & sleep 8; DISPLAY=:99 xdotool search --name 'about:blank' | head -1".into()],
        ExecOptions::new(),
    )
    .expect("browser");
    let windows = env
        .exec(
            &["/bin/sh".into(), "-c".into(),
              "DISPLAY=:99 xdotool search --class chromium | head -1".into()],
            ExecOptions::new(),
        )
        .expect("search");
    assert_eq!(
        windows.status,
        0,
        "没找到 chromium 窗口：{}",
        String::from_utf8_lossy(&windows.stderr)
    );

    // VNC 必须带密码：容器档位每次建容器都随机生成一个
    let env_var = std::process::Command::new("docker")
        .args([
            "inspect",
            "-f",
            "{{range .Config.Env}}{{println .}}{{end}}",
            container_for(&user, "it-gui-apps").as_str(),
        ])
        .output()
        .expect("inspect env");
    let env_text = String::from_utf8_lossy(&env_var.stdout);
    assert!(
        env_text.contains("POINTER_VNC_PASSWORD="),
        "容器没注入 VNC 密码：{env_text}"
    );
    let x11vnc = env
        .exec(
            &["/bin/sh".into(), "-c".into(), "pgrep -a x11vnc | head -1".into()],
            ExecOptions::new(),
        )
        .expect("pgrep x11vnc");
    assert!(
        String::from_utf8_lossy(&x11vnc.stdout).contains("-rfbauth"),
        "x11vnc 没用 -rfbauth 启动：{}",
        String::from_utf8_lossy(&x11vnc.stdout)
    );
    // 接管面板改桌面尺寸时，服务端在容器里跑 `xrandr --fb WxH`；没有 -xrandr 时
    // x11vnc 不会把 RANDR 变更广播给客户端，画面停在旧尺寸上（只能缩放）。
    assert!(
        String::from_utf8_lossy(&x11vnc.stdout).contains("-xrandr"),
        "x11vnc 没带 -xrandr，客户端改不了分辨率：{}",
        String::from_utf8_lossy(&x11vnc.stdout)
    );

    // 容器剪贴板能写能读。
    // `xclip -i` 读完 stdin 后会 fork 一个常驻进程当 selection owner，它继承 exec 的
    // stdout/stderr；不重定向的话 envd 要等这两条管道 EOF 才返回，这条 exec 会挂住
    // （`env::clipboard::WRITE_SCRIPT` 里是同一处坑，写法保持一致）。断言不变。
    let clip = env
        .exec(
            &["/bin/sh".into(), "-c".into(),
              "printf 'hello-clip' | DISPLAY=:99 xclip -selection clipboard -i >/dev/null 2>&1; sleep 0.3; DISPLAY=:99 xclip -selection clipboard -o".into()],
            ExecOptions::new(),
        )
        .expect("clipboard");
    assert!(String::from_utf8_lossy(&clip.stdout).contains("hello-clip"));

    remove_container(&container_for(&user, "it-gui-apps"));
}

/// 真实 GUI 任务：点地址栏 → 输入 URL → 回车 → 页面变色 → 截图能看出变化。
///
/// 这是"桌面控制真的能干活"的判据——前面几个用例只证明单步动作不报错。
#[test]
#[ignore = "需要本机 docker"]
fn gui_task_navigates_and_screenshot_changes() {
    pointer_core::deployment_mode::init_from_env();

    use pointer_core::agents::computer::control::{ComputerControl, SandboxControl};
    use pointer_core::agents::computer::input::actions::MouseButton;

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }

    let cfg = ProviderConfig {
        admin_tier: Default::default(),
        tier: Some(Tier::Desktop),
        backend: Some(Backend::Docker),
        sandbox_url: None,
        volume_host_path: None,
        template: Some("pointer-sandbox-desktop:latest".to_string()),
        admins: Vec::new(),
        accounts: Default::default(),
        tier_backends: Default::default(),
        platform: true,
    };
    // 容器工作区只接受容器内路径，宿主临时目录会被拒绝；导航/截图与工作区无关。
    let user = test_user("it-gui-task");
    let env = resolve_session_env(&cfg, "it-gui-task", &user, None)
        .expect("resolve")
        .expect("env");
    let control = SandboxControl::new(env.clone());

    // 1. 起浏览器并等窗口出现
    env.exec(
        &["/bin/sh".into(), "-c".into(),
          "DISPLAY=:99 browser about:blank >/tmp/browser.log 2>&1 &".into()],
        ExecOptions::new(),
    )
    .expect("launch browser");

    let mut ready = false;
    for _ in 0..40 {
        let out = env
            .exec(
                &["/bin/sh".into(), "-c".into(),
                  "DISPLAY=:99 xdotool search --class chromium 2>/dev/null | head -1".into()],
                ExecOptions::new(),
            )
            .expect("search");
        if !String::from_utf8_lossy(&out.stdout).trim().is_empty() {
            ready = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    assert!(ready, "chromium 窗口没起来");
    std::thread::sleep(std::time::Duration::from_secs(2));

    let before = control.screenshot().expect("screenshot before");

    // 2. 点地址栏。窗口位置/尺寸不写死——openbox 规则会把浏览器拉满屏
    //    （profile 记住的旧尺寸会覆盖 --window-size），所以从 X 读实际几何再推算：
    //    地址栏在窗口顶部往下约 70px，水平取窗口中线。
    let geom = env
        .exec(
            &[
                "sh".to_string(),
                "-lc".to_string(),
                "DISPLAY=:99 xdotool getwindowgeometry --shell \
                 $(xdotool search --onlyvisible --class chromium | head -1)"
                    .to_string(),
            ],
            ExecOptions::new(),
        )
        .expect("window geometry");
    let geom = String::from_utf8_lossy(&geom.stdout);
    let field = |key: &str| -> i32 {
        geom.lines()
            .find_map(|l| l.strip_prefix(&format!("{key}=")))
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or_else(|| panic!("几何输出缺 {key}: {geom}"))
    };
    let addr_x = field("X") + field("WIDTH") / 2;
    let addr_y = field("Y") + 70;

    control
        .click(MouseButton::Left, Some(addr_x), Some(addr_y), 1)
        .expect("click address bar");
    std::thread::sleep(std::time::Duration::from_millis(300));

    // 3. 聚焦地址栏并输入 data URL。
    //    先 ctrl+L 再输入：点地址栏这一步验证鼠标能用，但"点完地址栏是否已就绪"
    //    受浏览器初始化时序影响（实测偶发：窗口已出现但工具栏还没响应）。
    //    ctrl+L 是确定性的，避免用例跟着时序飘。
    control.hotkey(&["ctrl".into(), "l".into()]).expect("focus omnibox");
    control.hotkey(&["ctrl".into(), "a".into()]).expect("select all");
    control
        .typing("data:text/html,<body bgcolor=red>POINTER")
        .expect("type url");
    std::thread::sleep(std::time::Duration::from_millis(300));
    control.press("return").expect("press enter");

    // 4. 等页面加载，截图应该明显变红
    let mut red_ratio = 0.0f64;
    for _ in 0..30 {
        std::thread::sleep(std::time::Duration::from_millis(500));
        let shot = control.screenshot().expect("screenshot after");
        let img = image::load_from_memory(&shot).expect("jpeg").to_rgb8();
        let mut red = 0u64;
        let total = u64::from(img.width()) * u64::from(img.height());
        for pixel in img.pixels() {
            let [r, g, b] = pixel.0;
            if r > 150 && g < 90 && b < 90 {
                red += 1;
            }
        }
        red_ratio = red as f64 / total as f64;
        if red_ratio > 0.2 {
            break;
        }
    }
    assert!(
        red_ratio > 0.2,
        "页面没有变红（红色像素占比 {red_ratio:.3}），导航可能没生效"
    );

    // 截图确实和点击前不同
    let after = control.screenshot().expect("screenshot final");
    assert_ne!(before, after, "截图前后一致，说明界面没变化");

    remove_container(&container_for(&user, "it-gui-task"));
}

/// 模型看到的画面必须来自容器：容器桌面刷红后，`capture_screen` 的帧应该是红的。
///
/// 这条挡的是"宿主截图 + 容器点击"的静默错位——坐标能对上、内容对不上。
#[test]
#[ignore = "需要本机 docker"]
fn capture_screen_reads_the_desktop() {
    pointer_core::deployment_mode::init_from_env();


    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }

    let cfg = ProviderConfig {
        admin_tier: Default::default(),
        tier: Some(Tier::Desktop),
        backend: Some(Backend::Docker),
        sandbox_url: None,
        volume_host_path: None,
        template: Some("pointer-sandbox-desktop:latest".to_string()),
        admins: Vec::new(),
        accounts: Default::default(),
        tier_backends: Default::default(),
        platform: true,
    };
    // 容器工作区只接受容器内路径，宿主临时目录会被拒绝；截帧来源与工作区无关。
    let user = test_user("it-capture");
    let env = resolve_session_env(&cfg, "it-capture", &user, None)
        .expect("resolve")
        .expect("env");

    // 把容器桌面刷成红色
    env.exec(
        &["/bin/sh".into(), "-c".into(),
          "DISPLAY=:99 browser 'data:text/html,<body bgcolor=red>' >/tmp/b.log 2>&1 &".into()],
        ExecOptions::new(),
    )
    .expect("launch browser");
    std::thread::sleep(std::time::Duration::from_secs(10));

    // 注意：这里不构造 ComputerState——它会初始化宿主输入后端（macOS 上起一个
    // 永不退出的主线程队列），测试进程会卡在退出阶段。取帧逻辑抽成了
    // `capture_container_frame`，和 `capture_screen` 里用的是同一份。
    let frame = pointer_core::agents::computer::state::ComputerState::capture_container_frame(env.clone())
        .expect("capture_container_frame");

    // 帧尺寸 = 容器虚拟屏，不是宿主显示器
    assert_eq!((frame.width, frame.height), (1920, 1080), "截图应来自容器虚拟屏");

    let img = image::load_from_memory(&frame.jpeg).expect("jpeg").to_rgb8();
    let total = u64::from(img.width()) * u64::from(img.height());
    let mut red = 0u64;
    for pixel in img.pixels() {
        let [r, g, b] = pixel.0;
        if r > 150 && g < 90 && b < 90 {
            red += 1;
        }
    }
    let ratio = red as f64 / total as f64;
    assert!(
        ratio > 0.2,
        "模型看到的帧不是容器桌面（红色占比 {ratio:.3}）——说明还在抓宿主屏"
    );

    remove_container(&container_for(&user, "it-capture"));
}

/// 没有窗口持有键盘焦点时，键盘动作必须**报错**，不能假装成功。
///
/// X 把按键发给当前聚焦窗口；没有焦点时按键被静默丢弃（退出码还是 0）。
/// 旧实现在这种情况下自己挑一个窗口（往往挑中根窗口）去 focus：文字丢了却报告
/// 成功，模型以为已经打进目标。现在的契约是明确报错，由模型先点窗口。
#[test]
#[ignore = "需要本机 docker"]
fn keyboard_without_focus_fails_loudly() {
    pointer_core::deployment_mode::init_from_env();

    use pointer_core::agents::computer::control::{ComputerControl, SandboxControl};

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }

    let cfg = ProviderConfig {
        admin_tier: Default::default(),
        tier: Some(Tier::Desktop),
        backend: Some(Backend::Docker),
        sandbox_url: None,
        volume_host_path: None,
        template: Some("pointer-sandbox-desktop:latest".to_string()),
        admins: Vec::new(),
        accounts: Default::default(),
        tier_backends: Default::default(),
        platform: true,
    };
    // 容器工作区只接受容器内路径，宿主临时目录会被拒绝；焦点/按键与工作区无关。
    let user = test_user("it-docker-focus");
    let env = resolve_session_env(&cfg, "it-docker-focus", &user, None)
        .expect("resolve")
        .expect("env");
    let control = SandboxControl::new(env.clone());

    let sh = |script: &str| {
        env.exec(
            &["sh".to_string(), "-lc".to_string(), script.to_string()],
            ExecOptions::new(),
        )
    };

    // 桌面上要有窗口：这样「没有焦点」才是真的没有焦点，而不是空桌面。
    sh("DISPLAY=:99 nohup /usr/local/bin/browser about:blank >/dev/null 2>&1 & sleep 6").expect("browser");
    let listed = sh("DISPLAY=:99 xdotool search --onlyvisible --name '.*' | wc -l").expect("search");
    assert!(
        String::from_utf8_lossy(&listed.stdout).trim().parse::<u32>().unwrap_or(0) > 0,
        "浏览器没有起来"
    );

    // 确定性制造"没有聚焦窗口"：杀掉窗口管理器。
    // openbox 会立刻把焦点还给窗口，靠 blur 无法稳定复现；没有 WM 时
    // `getactivewindow` 永远失败，X 的输入焦点是 PointerRoot，按键会被丢弃——
    // 这正是容器刚起来时的表现。
    sh("pkill -f openbox; sleep 1; true").expect("kill wm");

    // 新契约：没有焦点 → 明确报错，文案说清「没有窗口持有焦点」并给出下一步。
    let err = control
        .typing("focus-probe")
        .expect_err("没有焦点窗口时打字必须报错，不能报告成功");
    let msg = format!("{err:#}");
    eprintln!("没有焦点时 typing 的报错原文: {msg}");
    assert!(msg.contains("焦点"), "错误文案要说清没有窗口持有焦点：{msg}");
    assert!(
        msg.contains("点击") || msg.contains("launch_app"),
        "错误文案要告诉模型下一步怎么做：{msg}"
    );

    // press / hotkey 走同一个入口，同样不能静默成功。
    assert!(
        control.press("Escape").is_err(),
        "没有焦点时 press 不能报告成功"
    );
    assert!(
        control
            .hotkey(&["ctrl".to_string(), "l".to_string()])
            .is_err(),
        "没有焦点时 hotkey 不能报告成功"
    );

    remove_container(&container_for(&user, "it-docker-focus"));
}

/// 回归：容器重建后浏览器必须还能起来。
///
/// Chromium 在 profile 目录里留 `SingletonLock`（指向旧容器的 hostname）。
/// profile 挂在用户 home 挂载上之后，锁会跨容器存活，新容器里 Chromium 认为
/// "profile 正被另一台机器使用"直接退出——窗口永远不出现。
/// entrypoint 负责在锁属于别的 hostname 时清掉它。
#[test]
#[ignore = "需要本机 docker"]
fn browser_starts_after_container_recreation() {
    pointer_core::deployment_mode::init_from_env();

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }

    let cfg = ProviderConfig {
        admin_tier: Default::default(),
        tier: Some(Tier::Desktop),
        backend: Some(Backend::Docker),
        sandbox_url: None,
        volume_host_path: None,
        template: Some("pointer-sandbox-desktop:latest".to_string()),
        admins: Vec::new(),
        accounts: Default::default(),
        tier_backends: Default::default(),
        platform: true,
    };

    let launch = |env: &std::sync::Arc<dyn Environment>| -> usize {
        env.exec(
            &[
                "sh".to_string(),
                "-lc".to_string(),
                "DISPLAY=:99 nohup /usr/local/bin/browser about:blank >/tmp/b.log 2>&1 &".to_string(),
            ],
            ExecOptions::new(),
        )
        .expect("launch browser");
        for _ in 0..40 {
            let out = env
                .exec(
                    &[
                        "sh".to_string(),
                        "-lc".to_string(),
                        "DISPLAY=:99 xdotool search --class chromium 2>/dev/null | wc -l".to_string(),
                    ],
                    ExecOptions::new(),
                )
                .expect("search");
            let n = String::from_utf8_lossy(&out.stdout).trim().parse::<usize>().unwrap_or(0);
            if n > 0 {
                return n;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        0
    };

    // 第一轮：正常起来，并在 profile 里留下 SingletonLock。
    // 两轮必须传**同一个**工作区（`None` = 默认工作区）：容器指纹包含 workdir，值不同
    // 会被判成陈旧而重建，就测不到「重建后清锁」了。容器工作区只接受容器内路径，
    // 宿主临时目录会被拒绝。
    let user = test_user("it-docker-recreate");
    let container = container_for(&user, "it-docker-recreate-a");
    let env = resolve_session_env(&cfg, "it-docker-recreate-a", &user, None)
        .expect("resolve")
        .expect("env");
    assert!(launch(&env) > 0, "第一次启动就没窗口");

    // 模拟容器重建：删掉容器（profile 在宿主挂载上，锁会留下来）。
    remove_container(&container);

    // 第二轮：换一个会话（同用户 → 同一个 home 挂载），新容器必须能清掉旧锁。
    let env2 = resolve_session_env(&cfg, "it-docker-recreate-b", &user, None)
        .expect("resolve")
        .expect("env");
    assert!(
        launch(&env2) > 0,
        "容器重建后浏览器没起来（profile 的 SingletonLock 没被清理）"
    );

    remove_container(&container);
}

/// 容器剪贴板必须能原样存取 UTF-8，且文本只走 stdin（不参与命令行解析）。
///
/// RFB 的剪贴板只支持 Latin-1（中文会被 noVNC 换成 `?`），所以中文一律走容器内
/// `xclip`。这里在真容器里验证：写进去的中文能原样读回；带 shell 元字符的文本
/// 只当数据，容器里不会真的执行它。
#[test]
#[ignore = "需要本机 docker"]
fn desktop_clipboard_round_trips_utf8_through_xclip() {
    pointer_core::deployment_mode::init_from_env();

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }

    let cfg = ProviderConfig {
        admin_tier: Default::default(),
        tier: Some(Tier::Desktop),
        backend: Some(Backend::Docker),
        sandbox_url: None,
        volume_host_path: None,
        template: Some("pointer-sandbox-desktop:latest".to_string()),
        admins: Vec::new(),
        accounts: Default::default(),
        tier_backends: Default::default(),
        platform: true,
    };
    let user = test_user("it-desktop-clipboard");
    let env = resolve_session_env(&cfg, "it-desktop-clipboard", &user, None)
        .expect("resolve")
        .expect("docker 后端应返回环境");

    // 容器刚起来时 X 还没就绪，给 xclip 一点重试时间（不引入额外超时逻辑）。
    let marker = "/tmp/pointer-clipboard-should-not-exist";
    let text = format!("协和医院报销; rm -rf {marker}");
    let mut last = String::new();
    let mut written = false;
    for _ in 0..20 {
        match pointer_core::env::clipboard::write_clipboard(&*env, &text) {
            Ok(()) => {
                written = true;
                break;
            }
            Err(err) => {
                last = err.to_string();
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        }
    }
    assert!(written, "写容器剪贴板失败：{last}");

    let read = pointer_core::env::clipboard::read_clipboard(&*env).expect("读容器剪贴板");
    assert_eq!(read, text, "中文必须原样往返（RFB 那条路会变成 '?'）");

    // 文本没有进命令行：元字符没被执行，文件不该存在。
    let probe = env
        .exec(
            &[
                "/bin/sh".into(),
                "-c".into(),
                format!("test -e {marker} && echo exists || echo absent"),
            ],
            ExecOptions::new(),
        )
        .expect("probe");
    assert!(
        String::from_utf8_lossy(&probe.stdout).contains("absent"),
        "剪贴板文本被当成命令执行了"
    );

    remove_container(&container_for(&user, "it-desktop-clipboard"));
}

/// 容器档位 `TYPING` 的真机回归：非 ASCII 必须走容器剪贴板粘贴（`xdotool type`
/// 敲不进中文，会**静默丢字**），并且打完要把用户原来的剪贴板写回去；纯 ASCII
/// 仍然走 `xdotool type`，不能被中文分支吃掉。
///
/// 回读不靠 OCR / 截图：探针页把输入框内容映射到窗口标题
/// （`oninput` → `document.title`），再用 `xdotool getwindowname` 读回来。
/// 打字本身走生产路径 `SandboxControl::typing`。
#[test]
#[ignore = "需要本机 docker"]
fn desktop_typing_types_utf8_through_container_clipboard() {
    pointer_core::deployment_mode::init_from_env();

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }

    use pointer_core::agents::computer::control::{ComputerControl, SandboxControl};

    const CJK: &str = "腾讯财报0700";
    const ASCII: &str = "abc123";
    /// 打字前的哨兵：中文走粘贴，打完必须把它写回去。
    const SENTINEL: &str = "SENTINEL-ABC";
    /// 输入框内容 → 窗口标题，这样标题就是可回读的断言值。
    const PROBE_URL: &str =
        "data:text/html,<textarea id=t autofocus oninput=\"document.title=this.value\"></textarea>";

    let cfg = ProviderConfig {
        admin_tier: Default::default(),
        tier: Some(Tier::Desktop),
        backend: Some(Backend::Docker),
        sandbox_url: None,
        volume_host_path: None,
        template: Some("pointer-sandbox-desktop:latest".to_string()),
        admins: Vec::new(),
        accounts: Default::default(),
        tier_backends: Default::default(),
        platform: true,
    };
    let conversation = "it-desktop-typing";
    let user = test_user("it-desktop-typing");
    let env = resolve_session_env(&cfg, conversation, &user, None)
        .expect("resolve")
        .expect("docker 后端应返回环境");

    // 断言失败（panic）时也要删容器，别把测试容器留给下一轮。
    struct ContainerGuard(String);
    impl Drop for ContainerGuard {
        fn drop(&mut self) {
            remove_container(&self.0);
        }
    }
    let container = container_for(&user, conversation);
    let guard = ContainerGuard(container.clone());

    // 起 Chrome：生产同源的 `/usr/local/bin/browser`（自带 `--class=chromium`）。
    env.exec(
        &[
            "sh".into(),
            "-lc".into(),
            "DISPLAY=:99 nohup /usr/local/bin/browser about:blank \
             >/tmp/pointer-typing-browser.log 2>&1 &"
                .into(),
        ],
        ExecOptions::new(),
    )
    .expect("起 Chrome");

    // 等窗口出现（最多 15s）。
    let mut wid = String::new();
    for _ in 0..30 {
        let out = env
            .exec(
                &[
                    "sh".into(),
                    "-lc".into(),
                    "DISPLAY=:99 xdotool search --onlyvisible --class chromium 2>/dev/null | head -1"
                        .into(),
                ],
                ExecOptions::new(),
            )
            .expect("找 Chrome 窗口");
        let w = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !w.is_empty() {
            wid = w;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    assert!(
        !wid.is_empty(),
        "15s 内没等到 Chrome 窗口（容器内日志 /tmp/pointer-typing-browser.log）"
    );

    // 轮询窗口标题，最多 10s，返回最后一次读到的值（断言失败时能看到实际内容）。
    let wait_title = |wid: &str, needle: &str| -> String {
        let mut last = String::new();
        for _ in 0..50 {
            last = env
                .exec(
                    &[
                        "sh".into(),
                        "-lc".into(),
                        format!("DISPLAY=:99 xdotool getwindowname {wid} 2>/dev/null"),
                    ],
                    ExecOptions::new(),
                )
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
                .unwrap_or_default();
            if last.contains(needle) {
                return last;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        last
    };

    let control = SandboxControl::new(env.clone());

    // 导航到探针页（ctrl+l 聚焦地址栏 → 输入 → 回车）。
    control
        .hotkey(&["ctrl".into(), "l".into()])
        .expect("聚焦地址栏");
    control.wait(300).expect("wait");
    control.typing(PROBE_URL).expect("输入 data URL");
    control.press("Return").expect("打开 data URL");
    let title = wait_title(&wid, "data:text/html");
    eprintln!("after-nav    title=[{title}]");
    assert!(
        title.contains("data:text/html"),
        "探针页没打开，窗口标题：{title}"
    );

    // 剪贴板先放哨兵：中文分支会临时借用它，打完必须还原。
    control.set_clipboard_text(SENTINEL).expect("写容器剪贴板");
    assert_eq!(
        control
            .get_clipboard_text()
            .expect("读容器剪贴板")
            .as_deref(),
        Some(SENTINEL),
        "哨兵没写进容器剪贴板"
    );

    // 中文：生产路径必须改走剪贴板粘贴，否则只有 "0700" 进得去。
    control
        .hotkey(&["ctrl".into(), "a".into()])
        .expect("清空输入框");
    control.wait(200).expect("wait");
    control.typing(CJK).expect("typing 中文");
    let title = wait_title(&wid, CJK);
    eprintln!("after-cjk    title=[{title}]");
    assert!(
        title.contains(CJK),
        "窗口标题里没有中文（说明被静默丢字）：{title}"
    );
    let clip = control.get_clipboard_text().expect("读容器剪贴板");
    assert_eq!(
        clip.as_deref(),
        Some(SENTINEL),
        "打完中文后剪贴板没还原：{clip:?}"
    );

    // ASCII 对照：仍然走 `xdotool type`，并且要替换掉中文。
    control
        .hotkey(&["ctrl".into(), "a".into()])
        .expect("清空输入框");
    control.wait(200).expect("wait");
    control.typing(ASCII).expect("typing ASCII");
    let title = wait_title(&wid, ASCII);
    eprintln!("after-ascii  title=[{title}]");
    assert!(title.contains(ASCII), "窗口标题里没有 ASCII：{title}");
    assert!(!title.contains("腾讯"), "ASCII 分支没有替换掉中文：{title}");
    let clip = control.get_clipboard_text().expect("读容器剪贴板");
    assert_eq!(
        clip.as_deref(),
        Some(SENTINEL),
        "ASCII 分支动了剪贴板：{clip:?}"
    );
    eprintln!("clipboard-restored=[{clip:?}]");

    // 显式删容器，并确认真的没了（Guard 只是 panic 时的兜底）。
    drop(guard);
    let listed = std::process::Command::new("docker")
        .args(["ps", "-a", "--format", "{{.Names}}"])
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).to_string())
        .unwrap_or_default();
    assert!(
        !listed.lines().any(|line| line.trim() == container),
        "容器没删干净：{container}"
    );
    eprintln!("container-removed=[{container}]");
}
