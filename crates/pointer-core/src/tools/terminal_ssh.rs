//! SSH 判据：从一条 shell 命令里认出**真正会走 ssh 的那几段**。
//!
//! 取代旧的 `contains("ssh ")` 字符串匹配。那条判据把
//! `echo "ssh test ok"` / `grep -r "ssh " .` / `man ssh` 全当成 ssh，
//! 于是普通命令被塞进 PTY、被弹口令框；反过来 `bash -lc "ssh host"` 这种
//! 包了一层壳的写法又完全看不见。
//!
//! 这里只做静态解析：分段、去包装器、认 basename、看 `-o` 选项。
//! 不执行命令、不查 PATH、不做变量展开。

/// 会自己读终端口令的 OpenSSH 家族命令。
///
/// `ssh-keygen` / `ssh-add` / `sshd` 不在这里：它们不连远端、不弹口令。
const SSH_COMMANDS: &[&str] = &["ssh", "scp", "sftp", "ssh-copy-id"];

/// 命令前缀包装器：真正的命令在它们（和它们的开关）后面。
const WRAPPERS: &[&str] = &["env", "sudo", "time", "nohup", "command", "exec"];

/// shell 关键字：`for h in a b; do ssh $h …; done` 里真正的命令在 `do` 后面。
///
/// 只跳过**不会执行命令**的关键字；`fi` / `done` / `esac` 后面没有命令，跳不跳都一样。
const KEYWORDS: &[&str] = &["do", "then", "else", "elif", "if", "while", "until", "!", "{"];

/// 会「转手执行另一个命令」的前置工具。
///
/// 它们的开关**可能带值**（`timeout 5 ssh`、`sshpass -p x ssh`、`xargs -n1 ssh`、
/// `sudo -u root ssh`），光靠「跳开关」找命令会停在值上。所以对这几个工具额外往后
/// 找一次：只要后面某个 token 是 ssh 家族，就算这次调用会走 ssh。
///
/// 代价是 `xargs echo ssh` 这种「把 ssh 当参数传」的写法会被算成会走 ssh
/// （多占一次 PTY，最坏只是不弹框），比漏判安全。
const LAUNCHERS: &[&str] = &[
    "env", "sudo", "time", "nohup", "command", "exec", "xargs", "timeout", "sshpass", "nice",
    "stdbuf", "setsid", "watch",
];

/// 会执行字符串脚本的 shell：`sh -c "ssh host"` 要往里再解析一层。
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ash", "ksh"];

/// `sh -c` 递归解析的上限：防止构造出的深层嵌套把栈打穿。
const MAX_SHELL_DEPTH: usize = 4;

/// 抽出命令里每一处 ssh 家族调用，`argv[0]` 是命令本身（不含路径）。
///
/// 例：`bash -lc "ssh -p 22 root@host"` → `[["ssh", "-p", "22", "root@host"]]`。
pub fn ssh_invocations(command: &str) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    collect_invocations(command, 0, &mut out);
    out
}

/// 这条命令里有没有**会等口令**的 ssh 调用。
///
/// 带 `BatchMode=yes` / `PasswordAuthentication=no` /
/// `PreferredAuthentications=publickey` 的调用不算——那些只会走密钥，
/// 等不到输入就该直接失败，不该给用户弹框。
pub fn wants_interactive_ssh(command: &str) -> bool {
    ssh_invocations(command)
        .iter()
        .any(|argv| !blocks_interactive_auth(&argv[1..]))
}

fn collect_invocations(command: &str, depth: usize, out: &mut Vec<Vec<String>>) {
    for segment in split_segments(command) {
        let tokens = tokenize(&segment);
        let Some(index) = command_index(&tokens) else {
            continue;
        };
        let base = basename(&tokens[index]);
        if SSH_COMMANDS.contains(&base) {
            let mut argv = vec![base.to_string()];
            argv.extend(tokens[index + 1..].iter().cloned());
            out.push(argv);
            continue;
        }
        if depth < MAX_SHELL_DEPTH && SHELLS.contains(&base) {
            if let Some(script) = shell_script(&tokens[index + 1..]) {
                collect_invocations(script, depth + 1, out);
            }
            continue;
        }
        // 前置工具的开关带值时（`timeout 5 ssh` / `xargs -n1 ssh` /
        // `sudo -u root ssh`），`command_index` 会停在那个值上。只在**行首是 launcher**
        // 时才往后找 ssh，`echo ssh host` / `man ssh` 仍然不会误判。
        if let Some(head) = tokens.iter().find(|token| !is_assignment(token)) {
            if LAUNCHERS.contains(&basename(head)) {
                if let Some(pos) = tokens
                    .iter()
                    .position(|token| SSH_COMMANDS.contains(&basename(token)))
                {
                    let mut argv = vec![basename(&tokens[pos]).to_string()];
                    argv.extend(tokens[pos + 1..].iter().cloned());
                    out.push(argv);
                }
            }
        }
    }
}

/// 按 `|` / `||` / `&&` / `&` / `;` / 换行切成独立命令段（引号内的不算）。
fn split_segments(command: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = command.chars().peekable();
    while let Some(ch) = chars.next() {
        match quote {
            Some(q) => {
                current.push(ch);
                if ch == q {
                    quote = None;
                }
            }
            None => match ch {
                '\'' | '"' => {
                    quote = Some(ch);
                    current.push(ch);
                }
                '\\' => {
                    current.push(ch);
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                }
                '|' | ';' | '\n' | '&' => {
                    segments.push(std::mem::take(&mut current));
                    // `||` / `&&` 的第二个字符不用再切一次。
                    if (ch == '|' || ch == '&') && chars.peek() == Some(&ch) {
                        chars.next();
                    }
                }
                _ => current.push(ch),
            },
        }
    }
    segments.push(current);
    segments
}

/// 按空白切词，保留引号内的整体（引号本身去掉），处理反斜杠转义。
fn tokenize(segment: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut quote: Option<char> = None;
    let mut chars = segment.chars().peekable();
    while let Some(ch) = chars.next() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            None => match ch {
                '\'' | '"' => {
                    quote = Some(ch);
                    has_token = true;
                }
                '\\' => {
                    if let Some(next) = chars.next() {
                        current.push(next);
                        has_token = true;
                    }
                }
                c if c.is_whitespace() => {
                    if has_token {
                        tokens.push(std::mem::take(&mut current));
                        has_token = false;
                    }
                }
                _ => {
                    current.push(ch);
                    has_token = true;
                }
            },
        }
    }
    if has_token {
        tokens.push(current);
    }
    tokens
}

/// 真正的命令在哪个 token 上：跳过 `VAR=value` 赋值、shell 关键字、包装器及其开关。
///
/// 包装器的开关**带值**时（`sudo -u root ssh host`、`timeout 5 ssh host`），这里会停在
/// 值上；调用方再用 [`LAUNCHERS`] 往后兜一次。
fn command_index(tokens: &[String]) -> Option<usize> {
    let mut index = 0;
    while index < tokens.len() {
        let token = tokens[index].as_str();
        if is_assignment(token) {
            index += 1;
            continue;
        }
        if KEYWORDS.contains(&token) {
            index += 1;
            continue;
        }
        if WRAPPERS.contains(&basename(token)) {
            index += 1;
            continue;
        }
        if token.starts_with('-') {
            index += 1;
            continue;
        }
        return Some(index);
    }
    None
}

/// `FOO=1` 形态的赋值（左边是合法变量名，不是路径、不是 `-o X=Y`）。
fn is_assignment(token: &str) -> bool {
    let Some((key, _)) = token.split_once('=') else {
        return false;
    };
    let mut chars = key.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn basename(token: &str) -> &str {
    token.rsplit('/').next().unwrap_or(token)
}

/// shell 的 `-c` 后面那个脚本参数（`-c` / `-lc` / `-ic` 都认）。
fn shell_script(args: &[String]) -> Option<&str> {
    for (index, arg) in args.iter().enumerate() {
        if arg.starts_with('-') && !arg.starts_with("--") && arg.contains('c') {
            return args.get(index + 1).map(String::as_str);
        }
    }
    None
}

/// 这条调用是否明确只用密钥、不会等口令。
///
/// `-o X=Y` 与 `-oX=Y` 两种写法都会落到同一个 token 上（`X=Y` / `-oX=Y`），
/// 统一剥掉前导 `-o` 再按 `key=value` 精确比。
fn blocks_interactive_auth(args: &[String]) -> bool {
    args.iter().any(|arg| {
        let lowered = arg.trim().to_ascii_lowercase();
        let option = lowered.strip_prefix("-o").unwrap_or(&lowered);
        let Some((key, value)) = option.split_once('=') else {
            return false;
        };
        matches!(
            (key.trim(), value.trim()),
            ("batchmode", "yes")
                | ("passwordauthentication", "no")
                | ("preferredauthentications", "publickey")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::{ssh_invocations, wants_interactive_ssh};

    /// 裸调用、带路径、带赋值、带包装器都要认得出来。
    #[test]
    fn recognises_plain_and_prefixed_ssh_invocations() {
        for command in [
            "ssh user@host",
            "ssh -p 22 user@host",
            "/usr/bin/ssh user@host",
            "FOO=1 ssh user@host",
            "sudo ssh user@host",
            "env FOO=1 ssh user@host",
            "scp -r a/ h:/tmp",
            "sftp user@host",
            "ssh-copy-id user@host",
        ] {
            assert!(wants_interactive_ssh(command), "应判为交互式 ssh：{command}");
        }
    }

    /// 只是**提到** ssh 的普通命令不能被误判。
    #[test]
    fn ignores_commands_that_merely_mention_ssh() {
        for command in [
            "echo \"ssh test ok\"",
            "grep -r \"ssh \" .",
            "man ssh",
            "ssh-keygen -t ed25519",
            "ssh-add ~/.ssh/id_ed25519",
            "git status",
            "cat ~/.ssh/config",
        ] {
            assert!(
                !wants_interactive_ssh(command),
                "不该判为交互式 ssh：{command}"
            );
        }
    }

    /// `sh -c` / `bash -lc` 包一层壳，里面才是真正的调用。
    #[test]
    fn looks_through_a_shell_wrapper() {
        assert!(wants_interactive_ssh("bash -lc \"ssh root@host\""));
        assert!(wants_interactive_ssh("sh -c 'ssh root@host'"));
        assert!(!wants_interactive_ssh("bash -lc \"echo ssh test ok\""));
        assert_eq!(
            ssh_invocations("bash -lc \"ssh -p 22 root@host\""),
            vec![vec!["ssh", "-p", "22", "root@host"]]
        );
    }

    /// 明确只用密钥的调用不弹框（`-o X=Y` 与 `-oX=Y` 两种写法）。
    #[test]
    fn key_only_invocations_do_not_want_interaction() {
        for command in [
            "ssh -o BatchMode=yes user@host",
            "ssh -oBatchMode=yes user@host",
            "ssh -o batchmode=yes user@host",
            "ssh -o PasswordAuthentication=no user@host",
            "ssh -oPasswordAuthentication=no user@host",
            "ssh -o PreferredAuthentications=publickey user@host",
        ] {
            assert!(
                !wants_interactive_ssh(command),
                "密钥调用不该弹框：{command}"
            );
        }
    }

    /// 一条命令里混着多个段：任一段要口令就算要口令。
    #[test]
    fn any_interactive_segment_wins() {
        assert!(wants_interactive_ssh("ls -la && ssh user@host"));
        assert!(wants_interactive_ssh("ssh -o BatchMode=yes a || ssh b"));
        assert!(wants_interactive_ssh("cd /tmp; ssh user@host | tee log"));
        assert!(!wants_interactive_ssh("ls -la && git status"));
    }

    /// 边角表：左边一条命令，右边「会不会走 ssh」。
    ///
    /// 这张表锁的是**判据的边界**，不是覆盖率：heredoc、行续、`for … do`、
    /// `xargs`/`timeout`/`sshpass` 这类开关带值的前置工具、变量间接，都不是
    /// 「按空格切一刀」能认出来的写法。
    #[test]
    fn parser_edge_case_table() {
        const CASES: &[(&str, bool)] = &[
            // —— 会走 ssh ——
            ("ssh host", true),
            // heredoc：`<<EOF` 之后的内容是新行上的普通命令，不能算进这次调用
            ("ssh host <<EOF\nls\nEOF", true),
            // 行续：`ssh \` + 换行 + `host` 是同一条命令
            ("ssh \\\n  host", true),
            // 关键字后面才是命令
            ("for h in a b; do ssh $h uptime; done", true),
            ("if ssh host true; then echo ok; fi", true),
            // 前置工具的开关带值
            ("xargs -n1 ssh", true),
            ("timeout 5 ssh host", true),
            ("sshpass -p x ssh host", true),
            ("nice -n 5 ssh host", true),
            ("sudo -u root ssh host", true),
            // 包装器 / 多层壳
            ("sudo ssh host", true),
            ("sh -c 'ssh host'", true),
            ("bash -lc \"scp a b:/tmp\"", true),
            // 只要允许口令认证就仍要交互
            ("ssh -o PreferredAuthentications=publickey,password host", true),
            // —— 不走 ssh ——
            ("ssh-keygen -t rsa", false),
            ("ssh-add ~/.ssh/id_ed25519", false),
            ("man ssh", false),
            ("echo ssh host", false),
            ("cat ssh.txt", false),
            // 变量间接：`C=ssh; $C host` 静态看不见，宁可漏判不可误判
            ("C=ssh; $C host", false),
            ("ssh -oBatchMode=yes host", false),
            (
                "ssh -o BatchMode=yes -o StrictHostKeyChecking=no host",
                false,
            ),
        ];
        for (command, expected) in CASES {
            assert_eq!(
                wants_interactive_ssh(command),
                *expected,
                "判据不符：{command:?}（期望 {expected}）"
            );
        }

        // heredoc 只算**一次**调用：正文里的 `ls` 不能被当成 ssh 的参数。
        assert_eq!(
            ssh_invocations("ssh host <<EOF\nls\nEOF"),
            vec![vec!["ssh", "host", "<<EOF"]]
        );
        // 行续拼回一条调用，`\n` 是被续掉的那个字符，不当参数。
        assert_eq!(
            ssh_invocations("ssh \\\n  host").len(),
            1,
            "行续只应产生一次调用"
        );
    }
}
