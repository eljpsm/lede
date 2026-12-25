//! End-to-end tests of the binary: exit codes, stdout bytes, and the
//! requests that actually leave for the API. Every run gets a scratch HOME
//! and an empty environment, so the developer's real config is never read, and
//! a mock chat-completions server, so no test needs a network or a key.
//!
//! The unit tests cover the pieces. These cover the claim the pieces exist
//! to make: that inside `git commit -m "$(lede generate)"`, stdout is exactly one
//! well-formed message and nothing else.
//!
//! Shape of a test: build a `TempTree`, stage a change in its repo, start a
//! `mock_server` with canned replies, run the binary, assert on exit code
//! and output. `TempTree` cleans up on drop.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::thread::JoinHandle;

use tempfile::TempDir;

/// A scratch home and repository, removed on drop.
struct TempTree {
    root: TempDir,
}

impl TempTree {
    fn new(name: &str) -> Self {
        let root = tempfile::Builder::new()
            .prefix(&format!("lede-cli-{name}-"))
            .tempdir()
            .unwrap();
        std::fs::create_dir_all(root.path().join("home")).unwrap();
        std::fs::create_dir_all(root.path().join("repo")).unwrap();
        let tree = TempTree { root };
        git(&tree, &["init", "-q"]);
        git(&tree, &["config", "user.name", "test"]);
        git(&tree, &["config", "user.email", "test@example.com"]);
        tree
    }

    fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    fn repo(&self) -> PathBuf {
        self.root.path().join("repo")
    }

    fn config_dir(&self) -> PathBuf {
        self.home().join(".config/lede")
    }

    fn stage_file(&self, file_name: &str, contents: &str) {
        std::fs::write(self.repo().join(file_name), contents).unwrap();
        git(self, &["add", file_name]);
    }
}

/// A command in the tree's repo with an empty environment, except for PATH
/// and what `make coverage` needs. Git hooks set GIT_DIR, and a test that
/// inherits it writes into the real repository.
fn command(tree: &TempTree, program: &str) -> Command {
    let mut command = Command::new(program);
    command
        .current_dir(tree.repo())
        .env_clear()
        .envs(std::env::vars_os().filter(|(name, _)| name == "PATH" || name == "LLVM_PROFILE_FILE"))
        .env("HOME", tree.home());
    command
}

fn git(tree: &TempTree, args: &[&str]) {
    let status = command(tree, "git").args(args).status().unwrap();
    assert!(status.success(), "git {args:?} failed");
}

/// One canned successful chat-completions reply carrying `content`.
fn chat_response(content: &str) -> (u16, String) {
    let body = serde_json::json!({
        "id": "chatcmpl-test",
        "object": "chat.completion",
        "choices": [{
            "index": 0,
            "finish_reason": "stop",
            "message": {"role": "assistant", "content": content},
        }],
    })
    .to_string();
    (200, body)
}

/// A captured request: what actually left for the API.
struct Request {
    headers: String,
    body: String,
}

impl Request {
    fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body).unwrap()
    }
}

/// Serve one canned (status, body) per accepted connection, then stop.
/// Every response has a Location, which only a 3xx status gives a meaning.
/// Returns the port and a handle yielding the requests received, so tests
/// can assert on what actually left for the API.
fn mock_server(responses: Vec<(u16, String)>) -> (u16, JoinHandle<Vec<Request>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for (status, response_body) in responses {
            let (mut stream, _) = listener.accept().unwrap();
            requests.push(read_request(&mut stream));
            let response = format!(
                "HTTP/1.1 {status} Mock\r\nContent-Type: application/json\r\n\
                 Location: https://moved.test/v1\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                response_body.len(),
                response_body,
            );
            stream.write_all(response.as_bytes()).unwrap();
        }
        requests
    });
    (port, handle)
}

/// Enough HTTP to serve one client: read headers, honor Content-Length,
/// split the two apart.
fn read_request(stream: &mut impl Read) -> Request {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = stream.read(&mut chunk).unwrap();
        if n == 0 {
            return Request {
                headers: String::from_utf8_lossy(&buf).into_owned(),
                body: String::new(),
            };
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(header_end) = find(&buf, b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&buf[..header_end]).to_lowercase();
            let content_length = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            while buf.len() < header_end + 4 + content_length {
                let n = stream.read(&mut chunk).unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            return Request {
                headers,
                body: String::from_utf8_lossy(&buf[header_end + 4..]).into_owned(),
            };
        }
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// `lede generate` configured for the mock server, with a fake key in the
/// environment.
fn generate(tree: &TempTree, port: u16) -> Command {
    let auth = "[auth]\nmode = \"bearer\"\nenv = \"OPENAI_API_KEY\"\n";
    generate_with_auth(tree, port, auth)
}

/// The same with `auth` as the [auth] table.
fn generate_with_auth(tree: &TempTree, port: u16, auth: &str) -> Command {
    std::fs::create_dir_all(tree.config_dir()).unwrap();
    // The trailing slash must not double up in the request path.
    std::fs::write(
        tree.config_dir().join("config.toml"),
        format!("base_url = \"http://127.0.0.1:{port}/v1/\"\nmodel = \"llama3\"\n{auth}"),
    )
    .unwrap();
    let mut command = command(tree, env!("CARGO_BIN_EXE_lede"));
    command.env("OPENAI_API_KEY", "test-key").arg("generate");
    command
}

fn lede(tree: &TempTree, port: u16, args: &[&str]) -> Output {
    generate(tree, port).args(args).output().unwrap()
}

/// The user message of the only request a run makes.
fn described(tree: &TempTree) -> String {
    let (port, server) = mock_server(vec![chat_response("Add lib module")]);
    let output = lede(tree, port, &[]);
    assert!(output.status.success(), "stderr: {}", stderr_of(&output));
    let request = server.join().unwrap()[0].json();
    request["messages"][1]["content"].as_str().unwrap().into()
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn a_staged_change_yields_one_formatted_message_on_stdout() {
    let tree = TempTree::new("happy-path");
    tree.stage_file("lib.rs", "fn main() {}\n");
    let words = ["word"; 20].join(" ");
    let (port, server) = mock_server(vec![chat_response(&format!(
        "```\nAdd lib module\n\n{words}\n```"
    ))]);

    let output = lede(&tree, port, &[]);

    assert!(output.status.success(), "stderr: {}", stderr_of(&output));
    assert_eq!(
        stdout_of(&output),
        format!("Add lib module\n\n{}\n{}\n", &words[..69], &words[70..])
    );

    // The missing prompt file was written, reported on stderr only.
    assert!(stderr_of(&output).contains("wrote"));

    // The request carried the system prompt, the file list, and the diff.
    let requests = server.join().unwrap();
    let headers = &requests[0].headers;
    assert!(headers.starts_with("post /v1/chat/completions "));
    assert!(headers.contains("authorization: bearer test-key"));
    let request = requests[0].json();
    // Model and messages only, so any provider accepts it.
    assert_eq!(request.as_object().unwrap().len(), 2);
    assert_eq!(request["messages"][0]["role"], "system");
    assert_eq!(request["messages"][1]["role"], "user");
    let system = request["messages"][0]["content"].as_str().unwrap();
    assert!(system.starts_with("You write git commit messages."));
    let user = request["messages"][1]["content"].as_str().unwrap();
    assert!(user.starts_with("Staged files:\nA\tlib.rs\n\nStaged diff:\ndiff --git"));
    assert!(user.ends_with("\n+fn main() {}\n"));
}

#[test]
fn the_system_prompt_flag_reaches_the_request() {
    let tree = TempTree::new("system-prompt");
    tree.stage_file("lib.rs", "fn main() {}\n");
    std::fs::write(tree.home().join("mine.txt"), "be brief").unwrap();
    let (port, server) = mock_server(vec![chat_response("Add lib module")]);

    let output = lede(&tree, port, &["--system-prompt", "../home/mine.txt"]);

    assert!(output.status.success(), "stderr: {}", stderr_of(&output));
    let request = server.join().unwrap()[0].json();
    assert_eq!(request["messages"][0]["content"], "be brief");
}

#[test]
fn the_hint_reaches_the_model() {
    let tree = TempTree::new("hint");
    tree.stage_file("lib.rs", "fn main() {}\n");
    let (port, server) = mock_server(vec![chat_response("Add lib module")]);

    let output = lede(&tree, port, &["refactor only"]);

    assert!(output.status.success());
    let request = server.join().unwrap()[0].json();
    let user = request["messages"][1]["content"].as_str().unwrap();
    assert!(user.ends_with("\n\nAdditional context from the user: refactor only"));
}

#[test]
fn an_overlong_subject_gets_one_retry() {
    let tree = TempTree::new("retry");
    tree.stage_file("lib.rs", "fn main() {}\n");
    let long = "Add a subject line that is way too long to pass the fifty character check";
    let (port, server) = mock_server(vec![
        chat_response(&format!("{long}\n\nWhy.")),
        chat_response("```\nAdd lib module\n```"),
    ]);

    let output = lede(&tree, port, &[]);

    assert!(output.status.success(), "stderr: {}", stderr_of(&output));
    assert_eq!(stdout_of(&output), "Add lib module\n\nWhy.\n");
    let requests = server.join().unwrap();
    let [first, retry] = [requests[0].json(), requests[1].json()];
    assert_eq!(retry["messages"][0], first["messages"][0]);
    assert_eq!(retry["messages"][1], first["messages"][1]);
    assert_eq!(retry["messages"][2]["content"], format!("{long}\n\nWhy."));
    assert!(requests[1].body.contains("limit is 50"));
}

#[test]
fn a_retry_that_stays_long_falls_back_to_truncation() {
    let tree = TempTree::new("truncate");
    tree.stage_file("lib.rs", "fn main() {}\n");
    let long = "Add a subject line that is way too long to pass the fifty character check";
    let longer = format!("Sorry, here it is: {long}");
    let (port, _server) = mock_server(vec![chat_response(long), chat_response(&longer)]);

    let output = lede(&tree, port, &[]);

    assert!(output.status.success());
    assert!(stderr_of(&output).contains(long));
    let stdout = stdout_of(&output);
    let subject = stdout.lines().next().unwrap();
    assert!(subject.chars().count() <= 50, "subject too long: {subject}");
    assert!(long.starts_with(subject));
}

#[test]
fn the_model_override_reaches_the_request() {
    let tree = TempTree::new("model-override");
    tree.stage_file("lib.rs", "fn main() {}\n");
    let (port, server) = mock_server(vec![chat_response("Add lib module")]);

    let output = lede(&tree, port, &["-m", "qwen2.5-coder"]);

    assert!(output.status.success());
    let request = server.join().unwrap()[0].json();
    assert_eq!(request["model"], "qwen2.5-coder");
}

// The retry is best effort: when the second request fails outright, the
// first reply is still salvaged by truncation rather than failing the run.
#[test]
fn a_failed_retry_still_truncates() {
    let tree = TempTree::new("failed-retry");
    tree.stage_file("lib.rs", "fn main() {}\n");
    let long = "Add a subject line that is way too long to pass the fifty character check";
    // After one response the server is gone by the time the retry connects.
    for retry in [vec![], vec![chat_response("")]] {
        let (port, _server) = mock_server([vec![chat_response(long)], retry].concat());

        let output = lede(&tree, port, &[]);

        assert!(output.status.success(), "stderr: {}", stderr_of(&output));
        assert_eq!(
            stdout_of(&output),
            "Add a subject line that is way too long to pass\n"
        );
    }
}

// Without its SOCKS feature ureq ignores the variable and connects directly.
#[test]
fn a_socks_proxy_is_not_bypassed() {
    let tree = TempTree::new("socks");
    tree.stage_file("lib.rs", "fn main() {}\n");
    let (port, _server) = mock_server(vec![chat_response("Add lib module")]);

    // Nothing listens on port 1, so the proxy is down.
    let output = generate(&tree, port)
        .env("ALL_PROXY", "socks5://127.0.0.1:1")
        .output()
        .unwrap();

    assert!(!output.status.success());
}

#[test]
fn an_api_error_reports_status_and_message() {
    let tree = TempTree::new("api-error");
    tree.stage_file("lib.rs", "fn main() {}\n");
    let error = r#"{"error": {"message": "Incorrect API key provided", "type": "auth"}}"#;
    let (port, _server) = mock_server(vec![(401, error.to_owned())]);

    let output = lede(&tree, port, &[]);

    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(
        stderr_of(&output).contains("API error (HTTP 401): Incorrect API key provided"),
        "stderr: {}",
        stderr_of(&output)
    );
}

#[test]
fn a_redirect_is_an_error_not_a_second_request() {
    let tree = TempTree::new("redirect");
    tree.stage_file("lib.rs", "fn main() {}\n");
    let (port, _server) = mock_server(vec![(302, String::new())]);

    let output = lede(&tree, port, &[]);

    assert!(!output.status.success());
    assert!(
        stderr_of(&output).contains("redirects to \"https://moved.test/v1\""),
        "stderr: {}",
        stderr_of(&output)
    );
}

#[test]
fn an_error_with_status_200_reports_its_message() {
    let tree = TempTree::new("error-200");
    tree.stage_file("lib.rs", "fn main() {}\n");
    let error = r#"{"error": {"message": "Provider returned error", "code": 502}}"#;
    let (port, _server) = mock_server(vec![(200, error.to_owned())]);

    let output = lede(&tree, port, &[]);

    assert!(!output.status.success());
    assert!(
        stderr_of(&output).contains("API error (HTTP 200): Provider returned error"),
        "stderr: {}",
        stderr_of(&output)
    );
}

#[test]
fn a_non_json_error_body_is_shown_as_it_is() {
    let tree = TempTree::new("plain-error");
    tree.stage_file("lib.rs", "fn main() {}\n");
    let (port, _server) = mock_server(vec![(502, "upstream exploded\ndetails\n".to_owned())]);

    let output = lede(&tree, port, &[]);

    assert!(!output.status.success());
    assert!(
        stderr_of(&output).contains("API error (HTTP 502): upstream exploded\ndetails\n"),
        "stderr: {}",
        stderr_of(&output)
    );
}

#[test]
fn an_unreachable_server_reports_the_url_and_the_reason() {
    let tree = TempTree::new("unreachable");
    tree.stage_file("lib.rs", "fn main() {}\n");

    let stderr = stderr_of(&lede(&tree, 1, &[]));

    assert!(stderr.contains("request to http://127.0.0.1:1/v1/chat/completions failed"));
    assert!(stderr.contains("Connection refused"), "stderr: {stderr}");
}

#[test]
fn an_empty_reply_is_an_error() {
    let tree = TempTree::new("empty-reply");
    tree.stage_file("lib.rs", "fn main() {}\n");
    let null = r#"{"choices": [{"message": {"content": null}}]}"#;
    for reply in [(200, null.to_owned()), chat_response("```\n```")] {
        let (port, _server) = mock_server(vec![reply]);

        let output = lede(&tree, port, &[]);

        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(
            stderr_of(&output).contains("API returned an empty message"),
            "stderr: {}",
            stderr_of(&output)
        );
    }
}

#[test]
fn a_reply_cut_short_is_an_error() {
    let tree = TempTree::new("cut-short");
    tree.stage_file("lib.rs", "fn main() {}\n");
    for reason in ["length", "content_filter", "error"] {
        let (status, body) = chat_response("Add lib module with the");
        let (port, _server) = mock_server(vec![(status, body.replace("stop", reason))]);

        let output = lede(&tree, port, &[]);

        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(
            stderr_of(&output).contains(&format!("finish_reason {reason}")),
            "stderr: {}",
            stderr_of(&output)
        );
    }
}

#[test]
fn a_reply_with_no_choices_is_an_error() {
    let tree = TempTree::new("no-choices");
    tree.stage_file("lib.rs", "fn main() {}\n");
    let (port, _server) = mock_server(vec![(200, r#"{"choices": []}"#.to_owned())]);

    let output = lede(&tree, port, &[]);

    assert!(!output.status.success());
    assert!(
        stderr_of(&output).contains("API returned no choices"),
        "stderr: {}",
        stderr_of(&output)
    );
}

#[test]
fn nothing_staged_fails_before_config_loading() {
    let tree = TempTree::new("nothing-staged");
    std::fs::write(tree.repo().join("untracked.txt"), "untracked\n").unwrap();

    let output = command(&tree, env!("CARGO_BIN_EXE_lede"))
        .arg("generate")
        .output()
        .unwrap();

    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(
        stderr_of(&output).contains("nothing staged"),
        "stderr: {}",
        stderr_of(&output)
    );
    // A doomed run must not bootstrap config files: the staged change is
    // read before config loading, and this pins that order.
    assert!(!tree.config_dir().exists());
}

#[test]
fn only_the_staged_edit_is_described() {
    let tree = TempTree::new("staged-edit");
    tree.stage_file("hello.txt", "hello\n");
    git(&tree, &["commit", "-qm", "init"]);
    tree.stage_file("hello.txt", "hello world\n");
    std::fs::write(tree.repo().join("hello.txt"), "unstaged\n").unwrap();

    let message = described(&tree);

    assert!(message.starts_with("Staged files:\nM\thello.txt\n\nStaged diff:\ndiff --git"));
    assert!(message.ends_with("-hello\n+hello world\n"));
}

#[test]
fn a_rename_has_both_paths_in_its_summary() {
    let tree = TempTree::new("rename");
    tree.stage_file("old.txt", "same\n");
    git(&tree, &["commit", "-qm", "init"]);
    git(&tree, &["mv", "old.txt", "new.txt"]);

    assert!(described(&tree).starts_with("Staged files:\nR100\told.txt\tnew.txt\n"));
}

#[test]
fn a_unicode_path_is_kept() {
    let tree = TempTree::new("unicode");
    tree.stage_file("caf\u{e9}.txt", "coffee\n");

    let message = described(&tree);

    assert!(message.starts_with("Staged files:\nA\tcaf\u{e9}.txt\n"));
    assert!(message.contains("+++ b/caf\u{e9}.txt\n"));
}

#[test]
fn a_subdirectory_still_sees_every_staged_file() {
    let tree = TempTree::new("subdirectory");
    git(&tree, &["config", "diff.relative", "true"]);
    std::fs::create_dir(tree.repo().join("docs")).unwrap();
    tree.stage_file("lib.rs", "fn main() {}\n");
    let (port, server) = mock_server(vec![chat_response("Add lib module")]);

    let output = generate(&tree, port)
        .current_dir(tree.repo().join("docs"))
        .output()
        .unwrap();

    assert!(output.status.success(), "stderr: {}", stderr_of(&output));
    assert!(server.join().unwrap()[0].body.contains("A\\tlib.rs"));
}

#[test]
fn a_large_staged_patch_is_truncated() {
    let tree = TempTree::new("large");
    tree.stage_file("large.txt", &"line\n".repeat(20_000));

    assert!(described(&tree).ends_with("[diff truncated: showing first 64 KiB of 118 KiB]"));
}

// Colors and diff tools from the user's git config would garble the diff. A
// textconv can decrypt a file that is staged encrypted.
#[test]
fn user_diff_settings_do_not_reach_the_model() {
    let tree = TempTree::new("diff-config");
    git(&tree, &["config", "color.diff", "always"]);
    git(&tree, &["config", "diff.external", "false"]);
    git(&tree, &["config", "diff.secret.textconv", "echo decrypted"]);
    std::fs::write(tree.repo().join(".git/info/attributes"), "* diff=secret").unwrap();
    tree.stage_file("lib.rs", "fn main() {}\n");

    assert!(described(&tree).ends_with("\n+fn main() {}\n"));
}

#[test]
fn a_submodule_is_described_by_its_commit() {
    let tree = TempTree::new("submodule");
    git(&tree, &["config", "diff.submodule", "diff"]);
    tree.stage_file("lib.rs", "fn main() {}\n");
    git(&tree, &["commit", "-qm", "init"]);
    git(&tree, &["clone", "-q", ".", "sub"]);
    git(&tree, &["add", "sub"]);

    assert!(described(&tree).contains("\n+Subproject commit "));
}

#[test]
fn a_non_repository_fails_before_config_loading() {
    let tree = TempTree::new("not-repo");
    let dir = tree.root.path().join("not-repo");
    std::fs::create_dir_all(&dir).unwrap();

    let output = command(&tree, env!("CARGO_BIN_EXE_lede"))
        .current_dir(dir)
        .arg("generate")
        .output()
        .unwrap();

    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    // git's own error is passed through, prefixed with the command that
    // failed.
    assert!(stderr_of(&output).contains("not a git repository"));
    assert!(!tree.config_dir().exists());
}

// OPENAI_API_KEY is set for other tools here. An [auth] table that does not
// name it must not send it.
#[test]
fn the_key_command_prompts_and_supplies_the_key() {
    let tree = TempTree::new("key-cmd");
    tree.stage_file("lib.rs", "fn main() {}\n");
    let (port, server) = mock_server(vec![chat_response("Add lib module")]);
    let typed = tree.home().join("typed");
    std::fs::write(&typed, "key-from-command\n").unwrap();

    let auth = "[auth]\nmode = \"bearer\"\ncommand = \"echo Password: >&2; read key; echo $key\"\n";
    let output = generate_with_auth(&tree, port, auth)
        .stdin(std::fs::File::open(typed).unwrap())
        .output()
        .unwrap();

    assert!(output.status.success(), "stderr: {}", stderr_of(&output));
    assert_eq!(stdout_of(&output), "Add lib module\n");
    assert!(stderr_of(&output).contains("Password:"));
    let requests = server.join().unwrap();
    assert!(
        requests[0]
            .headers
            .contains("authorization: bearer key-from-command"),
        "headers: {}",
        requests[0].headers
    );
}

#[test]
fn no_authentication_omits_the_authorization_header() {
    let tree = TempTree::new("no-auth");
    tree.stage_file("lib.rs", "fn main() {}\n");
    let (port, server) = mock_server(vec![chat_response("Add lib module")]);

    let output = generate_with_auth(&tree, port, "[auth]\nmode = \"none\"\n")
        .env_remove("OPENAI_API_KEY")
        .output()
        .unwrap();

    assert!(output.status.success(), "stderr: {}", stderr_of(&output));
    let requests = server.join().unwrap();
    assert!(!requests[0].headers.contains("authorization:"));
}

// `generate` writes a config.toml for the other tests. Here there is none.
#[test]
fn a_first_run_writes_the_default_files_and_names_the_missing_key() {
    let tree = TempTree::new("first-run");
    tree.stage_file("lib.rs", "fn main() {}\n");

    let output = command(&tree, env!("CARGO_BIN_EXE_lede"))
        .arg("generate")
        .output()
        .unwrap();

    assert!(tree.config_dir().join("config.toml").is_file());
    assert!(tree.config_dir().join("prompt.txt").is_file());

    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(
        stderr_of(&output).contains("OPENAI_API_KEY is not set"),
        "stderr: {}",
        stderr_of(&output)
    );
}

/// Run `lede init` sandboxed to the tree's home. `key` controls whether
/// OPENAI_API_KEY is present, which init's advisory check reports on.
fn lede_init(tree: &TempTree, key: Option<&str>) -> Output {
    let mut command = command(tree, env!("CARGO_BIN_EXE_lede"));
    // Relative, so ignored in favor of $HOME/.config.
    command.env("XDG_CONFIG_HOME", "relative").arg("init");
    if let Some(key) = key {
        command.env("OPENAI_API_KEY", key);
    }
    command.output().unwrap()
}

#[test]
fn init_writes_the_default_files_and_reports_them() {
    let tree = TempTree::new("init");

    let output = lede_init(&tree, Some("test-key"));

    assert!(output.status.success(), "stderr: {}", stderr_of(&output));
    let stdout = stdout_of(&output);
    assert!(stdout.contains("wrote"), "stdout: {stdout}");
    assert!(stdout.contains("config.toml"), "stdout: {stdout}");
    assert!(stdout.contains("prompt.txt"), "stdout: {stdout}");
    assert!(stdout.contains("the api key resolves"), "stdout: {stdout}");
    assert!(tree.config_dir().join("config.toml").is_file());
    assert!(tree.config_dir().join("prompt.txt").is_file());
}

// Idempotence is the promise that makes "run lede init" safe advice on any
// machine: a second run must keep user edits, not reset them to defaults.
#[test]
fn a_second_init_keeps_edited_files() {
    let tree = TempTree::new("init-again");
    lede_init(&tree, Some("test-key"));
    let file = tree.config_dir().join("config.toml");
    let edited = std::fs::read_to_string(&file).unwrap() + "# mine\n";
    std::fs::write(&file, &edited).unwrap();

    let output = lede_init(&tree, Some("test-key"));

    assert!(output.status.success(), "stderr: {}", stderr_of(&output));
    let stdout = stdout_of(&output);
    assert!(!stdout.contains("wrote"), "stdout: {stdout}");
    assert!(stdout.contains("kept existing"), "stdout: {stdout}");
    assert_eq!(std::fs::read_to_string(file).unwrap(), edited);
}

// The check is advisory: the files were written, so init succeeds and the
// missing key is a warning naming both ways to provide one.
#[test]
fn init_without_a_key_warns_but_succeeds() {
    let tree = TempTree::new("init-no-key");

    let output = lede_init(&tree, None);

    assert!(output.status.success(), "stderr: {}", stderr_of(&output));
    let stdout = stdout_of(&output);
    assert!(stdout.contains("warning:"), "stdout: {stdout}");
    assert!(
        stdout.contains("OPENAI_API_KEY is not set"),
        "stdout: {stdout}"
    );
    assert!(tree.config_dir().join("config.toml").is_file());
}

// A bare `lede` must not default to generating (and spending an API call);
// clap prints usage and exits nonzero.
#[test]
fn a_bare_invocation_fails_with_usage() {
    let tree = TempTree::new("bare");

    let output = command(&tree, env!("CARGO_BIN_EXE_lede")).output().unwrap();

    assert!(!output.status.success());
    assert!(
        stderr_of(&output).contains("Usage"),
        "stderr: {}",
        stderr_of(&output)
    );
    assert!(!tree.config_dir().exists());
}
