//! Gate for the MCP server: a real `11browser` process driven as a client
//! would drive it, over stdio and over HTTP, through a login form (fill,
//! submit, POST, redirect, cookie), plus the Claude Desktop config example.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{json, Value};
use test_support::{Req, Resp};

const BIN: &str = env!("CARGO_BIN_EXE_11browser");

fn site(r: &Req) -> Resp {
    let signed_in = r.header("cookie").is_some_and(|c| c.contains("sid=ok"));
    match (r.method.as_str(), r.path.as_str()) {
        ("GET", "/login") => Resp::html(
            "<title>Login</title><form method='post' action='/login'>\
             <label for='u'>Username</label><input id='u' name='user'>\
             <label for='p'>Password</label><input id='p' name='pass' type='password'>\
             <button>Sign in</button></form>",
        ),
        ("POST", "/login") => {
            let b = String::from_utf8_lossy(&r.body).into_owned();
            if b.contains("user=ada") && b.contains("pass=lovelace") {
                Resp::redirect(303, "/account").header("Set-Cookie", "sid=ok; Path=/")
            } else {
                Resp::html("<title>Login</title><p>Bad login</p>")
            }
        }
        ("GET", "/account") if signed_in => Resp::html("<title>Account</title><p>Hello Ada</p>"),
        ("GET", "/account") => Resp::redirect(302, "/login"),
        _ => Resp::new(404, "nope"),
    }
}

/// One JSON-RPC round trip, however the transport carries it.
type Call<'a> = dyn FnMut(&str, Value) -> Value + 'a;

fn tool(call: &mut Call, name: &str, args: Value) -> String {
    let r = call("tools/call", json!({ "name": name, "arguments": args }));
    assert_eq!(r["result"]["isError"], false, "{name}: {r}");
    r["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn ref_of(call: &mut Call, needle: &str) -> String {
    let snap = tool(call, "browser_snapshot", json!({}));
    let line = snap
        .lines()
        .find(|l| l.starts_with("- [") && l.contains(needle))
        .unwrap_or_else(|| panic!("no {needle:?} in\n{snap}"));
    line[3..line.find(']').unwrap()].to_owned()
}

/// The whole flow a client would run.
fn login_flow(call: &mut Call, base: &str) {
    let init = call("initialize", json!({ "protocolVersion": "2025-06-18" }));
    assert_eq!(init["result"]["serverInfo"]["name"], "11browser");
    let list = call("tools/list", json!({}));
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"browser_click") && names.contains(&"browser_network_requests"));

    // A protected page bounces to the login form.
    let t = tool(
        call,
        "browser_navigate",
        json!({ "url": format!("{base}/account") }),
    );
    assert!(t.contains("/login") && t.contains("Title: Login"), "{t}");

    let user = ref_of(call, "\"Username\"");
    let pass = ref_of(call, "\"Password\"");
    tool(call, "browser_fill", json!({ "ref": user, "value": "ada" }));
    tool(
        call,
        "browser_fill",
        json!({ "ref": pass, "value": "lovelace" }),
    );
    let submit = ref_of(call, "\"Sign in\"");
    let t = tool(call, "browser_click", json!({ "ref": submit }));
    assert!(
        t.contains("/account") && t.contains("Title: Account"),
        "{t}"
    );
    assert!(tool(call, "browser_snapshot", json!({})).contains("Hello Ada"));
    assert_eq!(
        tool(
            call,
            "browser_evaluate",
            json!({ "expression": "document.cookie" })
        ),
        "\"sid=ok\""
    );
    let net = tool(call, "browser_network_requests", json!({}));
    assert!(net.contains("POST 303") && net.contains("GET 200"), "{net}");
}

struct Stdio3 {
    child: Child,
    stdin: ChildStdin,
    out: BufReader<ChildStdout>,
    id: u64,
}

fn spawn_stdio(args: &[&str]) -> Stdio3 {
    let mut child = Command::new(BIN)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdin = child.stdin.take().unwrap();
    let out = BufReader::new(child.stdout.take().unwrap());
    Stdio3 {
        child,
        stdin,
        out,
        id: 0,
    }
}

impl Stdio3 {
    fn call(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let msg = json!({ "jsonrpc": "2.0", "id": self.id, "method": method, "params": params });
        writeln!(self.stdin, "{msg}").unwrap();
        let mut line = String::new();
        self.out.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }
}

impl Drop for Stdio3 {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[tokio::test]
async fn login_flow_over_stdio() {
    let web = test_support::Server::start(site).await;
    let base = web.url("");
    tokio::task::spawn_blocking(move || {
        let mut p = spawn_stdio(&["--allow-private-network", "mcp"]);
        login_flow(&mut |m, params| p.call(m, params), &base);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn login_flow_over_http_with_a_token() {
    let web = test_support::Server::start(site).await;
    let base = web.url("");
    tokio::task::spawn_blocking(move || {
        let mut child = Command::new(BIN)
            .args(["--allow-private-network", "mcp", "--http", "--port", "0"])
            .env("MCP_TOKEN", "t0ken")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut err = BufReader::new(child.stderr.take().unwrap());
        let mut line = String::new();
        err.read_line(&mut line).unwrap();
        let addr = line
            .trim()
            .strip_prefix("MCP listening on http://")
            .and_then(|s| s.strip_suffix("/mcp"))
            .unwrap()
            .to_owned();
        let mut id = 0;
        let mut post = |auth: &str, method: &str, params: Value| -> (String, String) {
            id += 1;
            let body = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
                .to_string();
            let mut s = std::net::TcpStream::connect(&addr).unwrap();
            write!(
                s,
                "POST /mcp HTTP/1.1\r\nHost: {addr}\r\n{auth}Content-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            let mut resp = String::new();
            s.read_to_string(&mut resp).unwrap();
            let (head, body) = resp.split_once("\r\n\r\n").unwrap();
            (head.lines().next().unwrap().to_owned(), body.to_owned())
        };
        assert!(post("", "initialize", json!({})).0.contains("401"));
        login_flow(
            &mut |m, params| {
                let (st, body) = post("Authorization: Bearer t0ken\r\n", m, params);
                assert!(st.contains("200"), "{st} {body}");
                serde_json::from_str(&body).unwrap()
            },
            &base,
        );
        let _ = child.kill();
        let _ = child.wait();
    })
    .await
    .unwrap();
}

/// The documented Claude Desktop entry, run the way Claude Desktop runs it:
/// its command and args, stdio, JSON-RPC lines. The binary is not on PATH in
/// a test, so the command name is swapped for the built path.
#[test]
fn documented_claude_desktop_config_launches_a_working_server() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/mcp/claude_desktop_config.json"
    );
    let cfg: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let entry = &cfg["mcpServers"]["11browser"];
    assert_eq!(entry["command"], "11browser");
    let args: Vec<&str> = entry["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    assert_eq!(args.first(), Some(&"mcp"));
    let mut p = spawn_stdio(&args);
    let init = p.call("initialize", json!({ "protocolVersion": "2025-06-18" }));
    assert_eq!(init["result"]["serverInfo"]["name"], "11browser");
    let list = p.call("tools/list", json!({}));
    assert!(list["result"]["tools"].as_array().unwrap().len() >= 10);
}
