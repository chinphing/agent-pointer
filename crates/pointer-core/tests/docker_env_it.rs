//! DockerEnv 真机集成测试（需要本机 docker / OrbStack）。
//!
//! ```bash
//! cargo test -p pointer-core --test docker_env_it -- --ignored --test-threads=1
//! ```

use std::io::Read;
use std::path::Path;

use pointer_core::env::docker::{DockerEnv, DockerSpec};
use pointer_core::env::pathmap::Mount;
use pointer_core::env::{Environment, ExecOptions, PtySpec};

fn docker_available() -> bool {
    std::process::Command::new("docker")
        .arg("info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn headless_image() -> String {
    std::env::var("POINTER_IT_DOCKER_IMAGE").unwrap_or_else(|_| {
        // 本机若还没打 headless 标签，允许回退到 light（旧名）。
        for name in [
            "pointer-sandbox-headless:latest",
            "pointer-sandbox-light:latest",
            "pointer-sandbox-container:latest",
        ] {
            let ok = std::process::Command::new("docker")
                .args(["image", "inspect", name])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if ok {
                return name.to_string();
            }
        }
        "pointer-sandbox-headless:latest".to_string()
    })
}

fn spec(name: &str, data_host: &Path) -> DockerSpec {
    DockerSpec {
        container: name.to_string(),
        image: headless_image(),
        mounts: vec![Mount::new(data_host, "/home/pointer/.pointer", false)],
        workdir: "/home/pointer/.pointer".into(),
        tier: pointer_core::env::provider::Tier::Headless,
        cpus: None,
        memory_mb: None,
        disk_mb: None,
        vnc_password: None,
    }
}

fn container_spec(name: &str, data_host: &Path) -> DockerSpec {
    DockerSpec {
        container: name.to_string(),
        image: "pointer-sandbox-desktop:latest".to_string(),
        mounts: vec![Mount::new(data_host, "/home/pointer/.pointer", false)],
        workdir: "/home/pointer/.pointer".into(),
        tier: pointer_core::env::provider::Tier::Desktop,
        cpus: Some(2.0),
        memory_mb: Some(2048),
        disk_mb: None,
        vnc_password: None,
    }
}

struct Guard(DockerEnv);
impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.destroy();
    }
}

#[test]
#[ignore = "需要本机 docker"]
fn docker_env_runs_commands_inside_container() {
    pointer_core::deployment_mode::init_from_env();

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hello.txt"), "from-host").unwrap();
    let env = DockerEnv::create(spec("pointer-it-docker-exec", dir.path())).expect("create");
    let _guard = Guard(env);
    let env = &_guard.0;

    let out = env
        .exec(
            &["/bin/sh".into(), "-c".into(), "pwd; uname -s; cat hello.txt".into()],
            ExecOptions::new(),
        )
        .expect("exec");
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status, 0, "stderr={}", String::from_utf8_lossy(&out.stderr));
    assert!(text.contains("/home/pointer/.pointer"), "cwd 应在数据根：{text}");
    assert!(text.contains("Linux"), "应在容器内运行：{text}");
    assert!(text.contains("from-host"), "应看到宿主文件（bind 挂载）：{text}");
}

#[test]
#[ignore = "需要本机 docker"]
fn docker_env_file_io_goes_through_envd() {
    pointer_core::deployment_mode::init_from_env();

    use std::path::PathBuf;

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let env = DockerEnv::create(spec("pointer-it-docker-envd-fs", dir.path())).expect("create");
    let _guard = Guard(env);
    let env = &_guard.0;

    let guest = PathBuf::from("/home/pointer/.pointer/envd-roundtrip.txt");
    env.write_file(&guest, b"hello-via-envd\n")
        .expect("write_file via envd");
    let got = env.read_file(&guest).expect("read_file via envd");
    assert_eq!(got, b"hello-via-envd\n");

    let host = std::fs::read_to_string(dir.path().join("envd-roundtrip.txt")).expect("host sees write");
    assert!(host.contains("hello-via-envd"), "{host}");

    // open_reader 走 Range
    let mut reader = env.open_reader(&guest).expect("open_reader");
    let mut buf = Vec::new();
    reader.read_to_end(&mut buf).expect("read_to_end");
    assert_eq!(buf, b"hello-via-envd\n");
}

#[test]
#[ignore = "需要本机 docker"]
fn docker_env_pdf_bytes_via_envd() {
    pointer_core::deployment_mode::init_from_env();

    use std::path::PathBuf;
    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let pdf_host = PathBuf::from("/tmp/pointer-chat-verify/sample-envd.pdf");
    let bytes = std::fs::read(&pdf_host).expect("sample pdf");
    let env = DockerEnv::create(spec("pointer-it-docker-envd-pdf", dir.path())).expect("create");
    let _guard = Guard(env);
    let env = &_guard.0;
    let guest = PathBuf::from("/home/pointer/.pointer/sample-envd.pdf");
    env.write_file(&guest, &bytes).expect("write pdf via envd");
    let got = env.read_file(&guest).expect("read pdf via envd");
    assert_eq!(got.len(), bytes.len());
    let pages = pointer_core::media::pdf::pdf_page_count(&got, "sample-envd.pdf").expect("pdfium");
    assert!(pages >= 1, "pages={pages}");
    eprintln!("pdf via envd ok pages={pages} bytes={}", got.len());
}

#[test]
#[ignore = "需要本机 docker"]
fn docker_env_media_understand_pdf_path() {
    pointer_core::deployment_mode::init_from_env();

    use pointer_core::env::{EnvironmentGuard, SessionEnv};
    use std::path::PathBuf;
    use std::sync::Arc;

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let att_dir = data.join("attachments").join("probe-conv");
    std::fs::create_dir_all(&att_dir).unwrap();
    let pdf_bytes = std::fs::read("/tmp/pointer-chat-verify/sample-envd.pdf").expect("sample pdf");
    let host_file = att_dir.join("abcd1234efef_sample-envd.pdf");
    std::fs::write(&host_file, &pdf_bytes).unwrap();

    let docker = Arc::new(DockerEnv::create(spec("pointer-it-mu-pdf", &data)).expect("create"));
    let env: Arc<dyn pointer_core::env::Environment> = docker.clone();
    let guest = PathBuf::from("/home/pointer/.pointer/attachments/probe-conv/abcd1234efef_sample-envd.pdf");
    assert!(env.metadata(&guest).expect("meta").is_file);
    let got = env.read_file(&guest).expect("read via envd");
    assert_eq!(got.len(), pdf_bytes.len());

    {
        let session = SessionEnv::wrap("it-user", "probe-conv", env.clone()).expect("session");
        let _guard = EnvironmentGuard::enter(session);

        let uri = "pointer-media://data:attachments/probe-conv/abcd1234efef_sample-envd.pdf";
        let resolved = pointer_core::media::resolve_media_ref(uri).expect("resolve data uri");
        eprintln!("resolve_media_ref => {}", resolved.display());
        assert_eq!(resolved, guest, "docker session must resolve to guest path");
        let again = env.read_file(&resolved).expect("read resolved guest");
        assert_eq!(again.len(), pdf_bytes.len());

        let bytes = pointer_core::media::read_media_ref_bytes(uri).expect("read via env");
        assert_eq!(bytes.len(), pdf_bytes.len());
    }

    drop(env);
    if let Ok(docker) = Arc::try_unwrap(docker) {
        let _ = docker.destroy();
    }
}


#[test]
#[ignore = "需要本机 docker"]
fn docker_env_host_sees_container_writes() {
    pointer_core::deployment_mode::init_from_env();

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let env = DockerEnv::create(spec("pointer-it-docker-write", dir.path())).expect("create");
    let _guard = Guard(env);
    let env = &_guard.0;

    env.exec(
        &["/bin/sh".into(), "-c".into(), "echo written-in-container > out.txt".into()],
        ExecOptions::new(),
    )
    .expect("exec");
    let host = std::fs::read_to_string(dir.path().join("out.txt")).expect("host read");
    assert!(host.contains("written-in-container"));
}

#[test]
#[ignore = "需要本机 docker"]
fn docker_env_pty_gets_a_tty() {
    pointer_core::deployment_mode::init_from_env();

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let env = DockerEnv::create(spec("pointer-it-docker-pty", dir.path())).expect("create");
    let _guard = Guard(env);
    let env = &_guard.0;

    let spec = PtySpec::new(vec![
        "/bin/sh".into(),
        "-c".into(),
        "tty; echo PTY_OK".into(),
    ]);
    let pty = env.pty_open(spec).expect("pty");
    let mut reader = pty.take_reader().expect("reader");
    let mut out = String::new();
    reader.read_to_string(&mut out).expect("read");
    assert!(out.contains("/dev/"), "应拿到真实 tty：{out}");
    assert!(out.contains("PTY_OK"), "{out}");
}

#[test]
#[ignore = "需要本机 docker"]
fn desktop_tier_has_desktop_and_can_screenshot() {
    pointer_core::deployment_mode::init_from_env();

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let env = DockerEnv::create(container_spec("pointer-it-docker-gui", dir.path())).expect("create");
    let _guard = Guard(env);
    let env = &_guard.0;

    assert_eq!(env.kind(), pointer_core::env::EnvKind::Desktop);
    assert!(env.capabilities().desktop);

    // DISPLAY 由 DockerEnv 自动注入，调用方不用自己写。
    let out = env
        .exec(
            &["/bin/sh".into(), "-c".into(), "echo $DISPLAY; xdpyinfo | head -3".into()],
            ExecOptions::new(),
        )
        .expect("exec");
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status, 0, "stderr={}", String::from_utf8_lossy(&out.stderr));
    assert!(text.contains(":99"), "DISPLAY 应注入 :99：{text}");
    assert!(text.contains("X.Org"), "X 服务应可用：{text}");

    // 截图：能产出真实 PNG，尺寸与虚拟屏一致。
    let shot = env
        .exec(
            &[
                "/bin/sh".into(),
                "-c".into(),
                "import -window root /tmp/shot.png && identify /tmp/shot.png".into(),
            ],
            ExecOptions::new(),
        )
        .expect("screenshot");
    let shot_text = String::from_utf8_lossy(&shot.stdout);
    assert_eq!(shot.status, 0, "stderr={}", String::from_utf8_lossy(&shot.stderr));
    assert!(shot_text.contains("1920x1080"), "截图尺寸不对：{shot_text}");
}

#[test]
#[ignore = "需要本机 docker"]
fn desktop_tier_applies_resource_limits() {
    pointer_core::deployment_mode::init_from_env();

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let env = DockerEnv::create(container_spec("pointer-it-docker-limits", dir.path())).expect("create");
    let _guard = Guard(env);

    let out = std::process::Command::new("docker")
        .args(["inspect", "-f", "{{.HostConfig.NanoCpus}} {{.HostConfig.Memory}}", "pointer-it-docker-limits"])
        .output()
        .expect("inspect");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.starts_with("2000000000 "), "CPU 限制没生效：{text}");
    assert!(text.trim().ends_with("2147483648"), "内存限制没生效：{text}");
}

#[test]
#[ignore = "需要本机 docker"]
fn disk_limit_degrades_gracefully_when_unsupported() {
    pointer_core::deployment_mode::init_from_env();

    use pointer_core::env::docker::DockerSpec;

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    // macOS（Docker Desktop / OrbStack）不支持 --storage-opt size=，
    // 期望：告警一次、退回不限磁盘、容器照常可用。
    let spec = DockerSpec {
        container: "pointer-it-disk-limit".to_string(),
        image: headless_image(),
        mounts: vec![Mount::new(dir.path(), "/home/pointer/.pointer", false)],
        workdir: "/home/pointer/.pointer".into(),
        tier: pointer_core::env::provider::Tier::Headless,
        cpus: Some(1.0),
        memory_mb: Some(1024),
        disk_mb: Some(4096),
        vnc_password: None,
    };
    let env = DockerEnv::create(spec).expect("磁盘限制不该导致建容器失败");
    let _guard = Guard(env);
    let out = _guard
        .0
        .exec(
            &["/bin/sh".into(), "-c".into(), "echo alive".into()],
            ExecOptions::new(),
        )
        .expect("exec");
    assert!(String::from_utf8_lossy(&out.stdout).contains("alive"));

    // 内存限制仍然生效（不该被磁盘回退连带丢掉）。
    let inspect = std::process::Command::new("docker")
        .args([
            "inspect",
            "-f",
            "{{.HostConfig.Memory}}",
            "pointer-it-disk-limit",
        ])
        .output()
        .expect("inspect");
    assert_eq!(
        String::from_utf8_lossy(&inspect.stdout).trim(),
        "1073741824"
    );
}

#[test]
#[ignore = "需要本机 docker"]
fn docker_env_pty_reports_exit_code() {
    pointer_core::deployment_mode::init_from_env();

    use pointer_core::env::PtySpec;

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let env = DockerEnv::create(spec("pointer-it-pty-exit", dir.path())).expect("create");
    let _guard = Guard(env);
    let env = &_guard.0;

    let pty = env
        .pty_open(PtySpec::new(vec![
            "/bin/sh".into(),
            "-c".into(),
            "echo done; exit 3".into(),
        ]))
        .expect("pty");

    let mut reader = pty.take_reader().expect("reader");
    let mut out = String::new();
    let _ = reader.read_to_string(&mut out);

    let mut code = None;
    for _ in 0..50 {
        if let Some(c) = pty.try_wait().expect("try_wait") {
            code = Some(c);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert_eq!(code, Some(3), "沙箱终端必须回报真实退出码，输出={out:?}");
}

#[test]
#[ignore = "需要本机 docker"]
fn docker_env_git_status_and_diff_work() {
    pointer_core::deployment_mode::init_from_env();

    use pointer_core::env::EnvironmentGuard;

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let run = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .expect("git");
        assert!(out.status.success(), "{:?}", String::from_utf8_lossy(&out.stderr));
    };
    run(&["init", "-q"]);
    run(&["config", "user.email", "t@example.com"]);
    run(&["config", "user.name", "t"]);
    std::fs::write(repo.join("a.txt"), "old\n").unwrap();
    run(&["add", "."]);
    run(&["commit", "-qm", "init"]);
    std::fs::write(repo.join("a.txt"), "old\nnew line\n").unwrap();

    let env = std::sync::Arc::new(DockerEnv::create(spec("pointer-it-git", repo)).expect("create"));
    env.exec(
        &[
            "git".into(),
            "config".into(),
            "--global".into(),
            "--add".into(),
            "safe.directory".into(),
            "*".into(),
        ],
        ExecOptions::new(),
    )
    .expect("safe.directory");

    // 变更列表（面板「变更」标签的数据来源）
    let dyn_env: std::sync::Arc<dyn pointer_core::env::Environment> = env.clone();
    let guard = EnvironmentGuard::enter(
        pointer_core::env::SessionEnv::wrap("it-user", "it-conv", dyn_env.clone()).expect("session"),
    );
    let guest_root = std::path::Path::new("/home/pointer/.pointer");
    let changes = pointer_core::workspace_read::git_status(dyn_env.as_ref(), guest_root)
        .expect("git_status");
    assert_eq!(changes.len(), 1, "应有 1 个变更: {changes:?}");
    assert_eq!(changes[0].path, "a.txt");

    let diff = pointer_core::workspace_read::git_diff(dyn_env.as_ref(), guest_root, "a.txt", None)
        .expect("git_diff");
    let rendered = serde_json::to_string(&diff.diff_lines).unwrap_or_default();
    assert!(
        rendered.contains("new line"),
        "diff 应包含新增行: {rendered}"
    );
    drop(guard);
    let _ = env.destroy();
}

#[test]
#[ignore = "需要本机 docker"]
fn stale_spec_container_is_recreated() {
    pointer_core::deployment_mode::init_from_env();

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }
    let dir = tempfile::tempdir().unwrap();

    // 模拟"旧契约"留下的容器：名字对、规格标签不对。
    let _ = std::process::Command::new("docker")
        .args(["rm", "-f", "pointer-it-stale"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    let started = std::process::Command::new("docker")
        .args([
            "run", "-d", "--name", "pointer-it-stale",
            "--label", "pointer.spec=stale-from-old-build",
            &headless_image(), "sleep", "infinity",
        ])
        .output()
        .expect("run");
    assert!(started.status.success(), "{}", String::from_utf8_lossy(&started.stderr));

    // 同名容器存在但规格不符 → 必须重建，而不是复用
    let env = DockerEnv::create(spec("pointer-it-stale", dir.path())).expect("create");
    let _guard = Guard(env);

    let label = std::process::Command::new("docker")
        .args([
            "inspect", "-f",
            "{{index .Config.Labels \"pointer.spec\"}}",
            "pointer-it-stale",
        ])
        .output()
        .expect("inspect");
    let label = String::from_utf8_lossy(&label.stdout).trim().to_string();
    assert_ne!(
        label, "stale-from-old-build",
        "旧规格容器没被重建，改了配置也不会生效"
    );
}

/// `create_new` 在容器档位的真机语义：`O_EXCL` 不覆盖、父目录顺带建好；
/// `write_file_sync` 写入后能读回、能覆盖。
///
/// `pointer_core::env::is_already_exists` 是 `pub(crate)`，集成测试（外部 crate）
/// 拿不到，这里按同一判据（错误链里是否有 `ErrorKind::AlreadyExists`）复刻一遍。
fn error_is_already_exists(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists)
    })
}

#[test]
#[ignore = "需要本机 docker"]
fn docker_env_create_new_is_exclusive() {
    pointer_core::deployment_mode::init_from_env();

    use std::path::PathBuf;

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let env = DockerEnv::create(spec("pointer-it-create-new", dir.path())).expect("create");
    let _guard = Guard(env);
    let env = &_guard.0;

    // 1) 目标不存在 → 写成，内容正确，宿主（bind 挂载）也看得见。
    let target = PathBuf::from("/home/pointer/.pointer/create-new.txt");
    env.create_new(&target, b"first")
        .expect("目标不存在时 create_new 应成功");
    assert_eq!(
        env.read_file(&target).expect("read back"),
        b"first",
        "首次写入的内容不对"
    );
    assert_eq!(
        std::fs::read(dir.path().join("create-new.txt")).expect("host read"),
        b"first",
        "宿主应看到容器内的写入"
    );

    // 2) 同一路径再来一次 → 必须失败，且是 AlreadyExists。
    let error = env
        .create_new(&target, b"second")
        .expect_err("目标已存在时 create_new 必须失败（O_EXCL）");
    assert!(
        error_is_already_exists(&error),
        "期望 AlreadyExists，实际: {error:#}"
    );

    // 3) 原文件一个字节都不能动。
    assert_eq!(
        env.read_file(&target).expect("read back after failure"),
        b"first",
        "失败的 create_new 不能截断 / 覆盖原文件"
    );

    // 4) 父目录不存在 → 按 write_file 的惯例先建父目录。
    let nested = PathBuf::from("/home/pointer/.pointer/deep/nested/pointer-thread.json");
    env.create_new(&nested, b"nested")
        .expect("父目录不存在时 create_new 也应成功");
    assert_eq!(
        env.read_file(&nested).expect("read nested"),
        b"nested"
    );
    assert_eq!(
        std::fs::read(dir.path().join("deep/nested/pointer-thread.json")).expect("host read nested"),
        b"nested"
    );

    // 5) write_file_sync：写入后能读回，且能覆盖已存在文件（fsync 不改变语义）。
    let sync_path = PathBuf::from("/home/pointer/.pointer/deep/memory.md");
    env.write_file_sync(&sync_path, b"first-sync\n")
        .expect("write_file_sync 首次写入");
    assert_eq!(env.read_file(&sync_path).expect("read sync"), b"first-sync\n");

    env.write_file_sync(&sync_path, b"second-sync\n")
        .expect("write_file_sync 覆盖已存在文件应成功");
    assert_eq!(
        env.read_file(&sync_path).expect("read sync again"),
        b"second-sync\n"
    );
    assert_eq!(
        std::fs::read(dir.path().join("deep/memory.md")).expect("host read sync"),
        b"second-sync\n"
    );
}

/// 配额必须真的落到 `docker run` 上。
///
/// 之前 `cpus/memory_mb/disk_mb` 全是 `None`，单个容器能吃满宿主。
#[test]
#[ignore = "需要本机 docker"]
fn container_gets_resource_limits() {
    pointer_core::deployment_mode::init_from_env();

    if !docker_available() {
        eprintln!("skip: docker 不可用");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = spec("pointer-sbx-it-limits", dir.path());
    cfg.cpus = Some(2.0);
    cfg.memory_mb = Some(1024);
    let _env = DockerEnv::create(cfg).expect("create");

    let out = std::process::Command::new("docker")
        .args([
            "inspect",
            "--format",
            "{{.HostConfig.Memory}} {{.HostConfig.NanoCpus}}",
            "pointer-sbx-it-limits",
        ])
        .output()
        .expect("docker inspect");
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let mut parts = text.split_whitespace();
    let memory: u64 = parts.next().unwrap_or("0").parse().unwrap_or(0);
    let nano: i64 = parts.next().unwrap_or("0").parse().unwrap_or(0);
    assert_eq!(memory, 1024 * 1024 * 1024, "内存上限没生效: {text}");
    assert_eq!(nano, 2_000_000_000, "CPU 上限没生效: {text}");

    let _ = std::process::Command::new("docker")
        .args(["rm", "-f", "pointer-sbx-it-limits"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}
