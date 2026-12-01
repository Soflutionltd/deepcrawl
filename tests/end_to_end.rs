//! The real executable, driven as an MCP host drives it. No network: these tests only
//! exercise what must hold before any page is asked for.

mod support;

use std::process::Command;

use serde_json::json;
use support::{Client, SERVER};

#[test]
fn the_server_introduces_itself_and_lists_its_six_tools() {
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
            "deepcrawl_clone",
            "deepcrawl_crawl",
            "deepcrawl_extract",
            "deepcrawl_map",
            "deepcrawl_scrape",
            "deepcrawl_screenshot"
        ]
    );
    // Only the clone writes: a host shows the others as safe to call.
    for tool in listed["result"]["tools"]
        .as_array()
        .expect("the tools are listed")
    {
        let read_only = tool["annotations"]["readOnlyHint"].as_bool();
        let expected = tool["name"] != "deepcrawl_clone";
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
        "Erreur: the selector of \"price\" is not valid CSS: div >> span"
    );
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
