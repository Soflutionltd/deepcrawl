//! The real executable, driven as an MCP host drives it. No network: these tests only
//! exercise what must hold before any page is asked for.

mod support;

use std::io::{BufRead, BufReader, Write};
use std::process::Command;

use serde_json::json;
use support::{Client, SERVER};

#[test]
fn the_server_introduces_itself_and_lists_its_ten_tools() {
    let mut client = Client::start();
    let listed = client.request("tools/list", json!({}));
    let mut names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .expect("the tools are listed")
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "deepcrawl_batch",
            "deepcrawl_clone",
            "deepcrawl_crawl",
            "deepcrawl_extract",
            "deepcrawl_interact",
            "deepcrawl_map",
            "deepcrawl_scrape",
            "deepcrawl_screenshot",
            "deepcrawl_search",
            "deepcrawl_track"
        ]
    );
    // The clone writes files, interact acts on pages and track keeps a reference on disk:
    // a host shows the others as safe to call.
    for tool in listed["result"]["tools"]
        .as_array()
        .expect("the tools are listed")
    {
        let read_only = tool["annotations"]["readOnlyHint"].as_bool();
        let expected = !["deepcrawl_clone", "deepcrawl_interact", "deepcrawl_track"]
            .contains(&tool["name"].as_str().expect("a tool has a name"));
        assert_eq!(read_only, Some(expected), "{}", tool["name"]);
    }
}

#[test]
fn every_tool_refuses_an_address_of_this_machine() {
    let mut client = Client::start();
    let clone_folder = std::env::temp_dir().join(format!("deepcrawl-e2e-{}", std::process::id()));
    let calls = [
        ("deepcrawl_scrape", json!({ "url": "http://127.0.0.1:9/" })),
        (
            "deepcrawl_scrape",
            json!({ "url": "http://localhost:9/", "jsRender": true }),
        ),
        ("deepcrawl_map", json!({ "url": "http://127.0.0.1:9/" })),
        (
            "deepcrawl_batch",
            json!({ "urls": ["http://127.0.0.1:9/", "http://10.0.0.1/"] }),
        ),
        ("deepcrawl_crawl", json!({ "url": "http://[::1]:9/" })),
        (
            "deepcrawl_clone",
            json!({ "url": "http://10.0.0.1/", "outputDir": clone_folder }),
        ),
        ("deepcrawl_scrape", json!({ "url": "file:///etc/hosts" })),
        (
            "deepcrawl_screenshot",
            json!({ "url": "http://127.0.0.1:9/" }),
        ),
        (
            "deepcrawl_extract",
            json!({ "url": "http://192.168.0.10/", "selectors": { "title": "h1" } }),
        ),
        (
            "deepcrawl_interact",
            json!({ "url": "http://127.0.0.1:9/", "actions": [{ "click": "button" }] }),
        ),
        (
            "deepcrawl_screenshot",
            json!({ "url": "file:///etc/hosts" }),
        ),
    ];
    for (tool, arguments) in calls {
        let answer = client.call(tool, arguments.clone());
        assert!(answer.is_error, "{tool} {arguments}: {}", answer.text);
        assert!(
            answer.text.contains("local or private address")
                || answer.text.contains("only http and https are read"),
            "{tool} {arguments}: {}",
            answer.text
        );
    }
    assert!(!clone_folder.exists(), "a refused clone writes nothing");
}

#[test]
fn a_proxy_on_this_machine_stops_the_server_with_the_reason() {
    for (proxy, said) in [
        (
            "http://buyer:hunter2@127.0.0.1:8080",
            "DEEPCRAWL_PROXY points at 127.0.0.1, a local or private address",
        ),
        (
            "socks5://buyer:hunter2@1.1.1.1:1080",
            "only http and https proxies are supported",
        ),
        ("buyer hunter2", "DEEPCRAWL_PROXY is not a URL"),
    ] {
        let run = Command::new(SERVER)
            .env("DEEPCRAWL_PROXY", proxy)
            .stdin(std::process::Stdio::null())
            .output()
            .expect("the server starts");
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(!run.status.success(), "{proxy} was accepted");
        assert!(stderr.contains(said), "{proxy}: {stderr}");
        assert!(
            !stderr.contains("hunter2"),
            "the password was printed: {stderr}"
        );
    }
}

#[test]
fn an_empty_proxy_variable_is_no_proxy() {
    let mut server = Command::new(SERVER);
    server.env("DEEPCRAWL_PROXY", "  ");
    let mut client = Client::launch(server);
    let listed = client.request("tools/list", json!({}));
    assert!(listed["result"]["tools"].is_array(), "{listed}");
}

/// A host that does not close the input asks the process to stop instead. The server
/// must then stop by itself, which is also when it quits the Chrome it started.
#[cfg(unix)]
#[test]
fn the_server_stops_when_it_is_asked_to() {
    for signal in ["-TERM", "-INT"] {
        let mut server = Command::new(SERVER)
            .env_remove("DEEPCRAWL_PROXY")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("the server starts");
        // Once it has answered, the server is up and listening for the signal.
        let mut input = server.stdin.take().expect("the server has an input");
        let mut output = BufReader::new(server.stdout.take().expect("the server has an output"));
        let hello = json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "deepcrawl-tests", "version": "1.0.0" },
            },
        });
        writeln!(input, "{hello}").expect("the server input is writable");
        let mut answer = String::new();
        output
            .read_line(&mut answer)
            .expect("the server output is readable");
        assert!(answer.contains("\"serverInfo\""), "{answer}");
        let sent = Command::new("kill")
            .args([signal, &server.id().to_string()])
            .status()
            .expect("kill runs");
        assert!(sent.success(), "{signal} could not be sent");

        let patience = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut stopped_by_itself = false;
        while !stopped_by_itself && std::time::Instant::now() < patience {
            stopped_by_itself = server
                .try_wait()
                .expect("the server can be waited for")
                .is_some();
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        if !stopped_by_itself {
            server.kill().expect("the server can be killed");
        }
        let exit = server.wait().expect("the server can be waited for");
        assert!(stopped_by_itself, "{signal}: the server did not stop");
        // Ended by its own code, not by the default effect of the signal.
        assert!(exit.success(), "{signal}: the server ended with {exit}");
    }
}

#[test]
fn a_search_that_cannot_be_asked_is_refused_before_any_engine_is() {
    let mut client = Client::start();
    for (arguments, said) in [
        (
            json!({ "query": "   " }),
            "query must be between 1 and 400 characters long",
        ),
        (
            json!({ "query": "rust", "maxResults": 50 }),
            "maxResults must be between 1 and 10",
        ),
        (
            json!({ "query": "rust", "market": "france" }),
            "market must look like",
        ),
    ] {
        let answer = client.call("deepcrawl_search", arguments.clone());
        assert!(answer.is_error, "{arguments}: {}", answer.text);
        assert!(answer.text.contains(said), "{arguments}: {}", answer.text);
    }
}

#[test]
fn a_clone_needs_an_absolute_folder() {
    let mut client = Client::start();
    let answer = client.call(
        "deepcrawl_clone",
        json!({ "url": "https://example.org/", "outputDir": "copies/site" }),
    );
    assert!(answer.is_error, "{}", answer.text);
    assert!(
        answer.text.contains("outputDir must be an absolute path"),
        "{}",
        answer.text
    );
}

#[test]
fn a_selector_that_is_not_css_is_refused_before_the_page_is_asked_for() {
    let mut client = Client::start();
    let answer = client.call(
        "deepcrawl_extract",
        json!({ "url": "https://example.org/", "selectors": { "price": "div >> span" } }),
    );
    assert!(answer.is_error, "{}", answer.text);
    assert_eq!(
        answer.text,
        "Error: the selector of \"price\" is not valid CSS: div >> span"
    );
}

#[test]
fn actions_that_cannot_be_done_as_written_are_refused_before_a_page_is_opened() {
    let mut client = Client::start();
    let page = "https://example.org/";
    for (actions, said) in [
        (
            json!([]),
            "actions must hold between 1 and 20 actions, got 0",
        ),
        (
            json!([{ "click": "a", "wait": 100 }]),
            "action 1: exactly one of click, type, press, scroll, wait and waitFor is expected",
        ),
        (
            json!([{ "click": "a" }, { "type": "input" }]),
            "action 2: type needs the text to type, in text",
        ),
        (
            json!([{ "click": "div >> a" }]),
            "action 1: \"div >> a\" is not valid CSS",
        ),
        (
            json!([{ "press": "F5" }]),
            "action 1: \"F5\" is not a key that can be pressed",
        ),
        (
            json!([{ "wait": 60000 }]),
            "action 1: wait must be between 1 and 10000 milliseconds",
        ),
        (
            json!([{ "click": "a", "text": "x" }]),
            "action 1: text only goes with type",
        ),
    ] {
        let answer = client.call(
            "deepcrawl_interact",
            json!({ "url": page, "actions": actions }),
        );
        assert!(answer.is_error, "{actions}: {}", answer.text);
        assert!(answer.text.contains(said), "{actions}: {}", answer.text);
    }
}

/// The server recognises a refusal of the engine by this sentence of Moli's. If a new
/// version of Moli words it differently, this test fails before a user notices.
#[test]
fn the_engine_refuses_private_addresses_even_when_not_asked_to() {
    // Ordinary ports: Moli refuses a few unusual ones before it looks at the address.
    for address in [
        "http://127.0.0.1:8080/",
        "http://10.0.0.5/",
        "http://[::1]:8080/",
    ] {
        // The option that blocks private networks is deliberately left out.
        let run = Command::new(SERVER)
            .args(["--moli-engine", "fetch", "--dump", "json", address])
            .output()
            .expect("the engine starts");
        assert!(!run.status.success(), "{address} was read");
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(
            stderr.contains("blocked private network address"),
            "{address}: {stderr}"
        );
        assert!(
            run.stdout.is_empty(),
            "{address}: something was written out"
        );
    }
}

#[test]
fn engine_mode_only_reads_pages() {
    // Moli's debugging server, which would otherwise listen on a local port.
    let run = Command::new(SERVER)
        .args(["--moli-engine", "serve"])
        .output()
        .expect("the engine starts");
    assert_eq!(run.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&run.stderr).contains("only the fetch command is available"),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
}

/// Started with a command, the executable runs it and ends instead of serving.
#[test]
fn a_command_refuses_an_address_of_this_machine_like_the_tool_does() {
    for command in ["scrape", "track", "crawl", "map"] {
        let run = Command::new(SERVER)
            .args([command, "http://127.0.0.1:8080/"])
            .env_remove("DEEPCRAWL_PROXY")
            .output()
            .expect("the command starts");
        assert_eq!(run.status.code(), Some(1), "{command}");
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(stderr.starts_with("Error:"), "{command}: {stderr}");
        assert!(
            run.stdout.is_empty(),
            "{command}: something was written out"
        );
    }
}

#[test]
fn the_command_line_says_its_version_and_refuses_what_it_does_not_know() {
    let version = Command::new(SERVER)
        .arg("--version")
        .output()
        .expect("the command starts");
    assert!(version.status.success());
    assert_eq!(
        String::from_utf8_lossy(&version.stdout).trim(),
        format!("deepcrawl-mcp {}", env!("CARGO_PKG_VERSION"))
    );

    let unknown = Command::new(SERVER)
        .args(["download", "https://example.com"])
        .output()
        .expect("the command starts");
    assert_eq!(unknown.status.code(), Some(2));
    assert!(unknown.stdout.is_empty());
}

/// `init` only looks at the home folder it is given: nothing of the machine running
/// the tests is read or changed.
#[test]
fn init_declares_the_server_in_the_clients_of_the_home_folder() {
    let home = std::env::temp_dir().join(format!("deepcrawl-init-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join(".cursor")).expect("the folder is created");
    let init = |arguments: &[&str]| {
        Command::new(SERVER)
            .arg("init")
            .args(arguments)
            .env("HOME", &home)
            .env("PATH", "")
            .output()
            .expect("the command starts")
    };
    let file = home.join(".cursor").join("mcp.json");

    let trial = init(&["--dry-run"]);
    assert!(trial.status.success());
    assert!(
        String::from_utf8_lossy(&trial.stdout).starts_with("Cursor: would be added to "),
        "{}",
        String::from_utf8_lossy(&trial.stdout)
    );
    assert!(!file.exists());

    let done = init(&[]);
    assert!(done.status.success());
    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).expect("the file is written"))
            .expect("the file is JSON");
    assert_eq!(written["mcpServers"]["deepcrawl-mcp"]["command"], "npx");

    // A client that is not installed is an error when it is asked for by name.
    let missing = init(&["--client", "claude-code"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&missing.stderr).starts_with("Claude Code: nothing changed"));

    let _ = std::fs::remove_dir_all(&home);
}

/// The copy of the executable that reads office documents, as the server starts it.
#[test]
fn the_office_reader_reads_a_word_document_and_refuses_what_is_not_one() {
    use std::process::Stdio;

    let read = |bytes: &[u8]| {
        let mut reader = Command::new(SERVER)
            .arg("--office-text")
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the reader starts");
        reader
            .stdin
            .take()
            .expect("the reader has an input")
            .write_all(bytes)
            .expect("the file is sent");
        reader.wait_with_output().expect("the reader ends")
    };

    let mut document = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    document
        .start_file("[Content_Types].xml", options)
        .expect("the part is started");
    document
        .write_all(b"<Types/>")
        .expect("the part is written");
    document
        .start_file("word/document.xml", options)
        .expect("the part is started");
    document
        .write_all(br#"<w:document xmlns:w="w"><w:body><w:p><w:r><w:t>Minutes of the meeting</w:t></w:r></w:p></w:body></w:document>"#)
        .expect("the part is written");
    let document = document
        .finish()
        .expect("the archive is closed")
        .into_inner();

    let answer = read(&document);
    assert!(
        answer.status.success(),
        "{}",
        String::from_utf8_lossy(&answer.stderr)
    );
    let text: serde_json::Value =
        serde_json::from_slice(&answer.stdout).expect("the answer is JSON");
    assert_eq!(text, json!({ "markdown": "Minutes of the meeting" }));

    let refusal = read(b"<html>not a document</html>");
    assert!(!refusal.status.success());
    assert!(refusal.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&refusal.stderr)
            .contains("not a Word, Excel or PowerPoint document")
    );
}
