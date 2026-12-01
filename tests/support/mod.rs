//! A minimal MCP client for the tests: it starts the real executable and talks to it
//! over standard input and output, as an MCP host does.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// The executable under test, as Cargo built it for this test run.
pub const SERVER: &str = env!("CARGO_BIN_EXE_deepcrawl-mcp");

pub struct Client {
    process: Child,
    /// Closed first when the test ends, which is how a host tells the server to stop.
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    next_id: u64,
}

/// What a tool answered: its text, and whether the server marked it as an error.
#[derive(Debug)]
pub struct ToolAnswer {
    pub text: String,
    pub is_error: bool,
}

impl Client {
    /// Starts the server, without a proxy whatever the machine running the tests has set.
    pub fn start() -> Self {
        let mut server = Command::new(SERVER);
        server.env_remove("DEEPCRAWL_PROXY");
        Self::launch(server)
    }

    /// Starts the server as the command describes it and completes the MCP handshake.
    pub fn launch(mut server: Command) -> Self {
        let mut process = server
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("the server starts");
        let input = process.stdin.take().expect("the server has an input");
        let output = BufReader::new(process.stdout.take().expect("the server has an output"));
        let mut client = Self {
            process,
            input: Some(input),
            output,
            next_id: 1,
        };
        client.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "deepcrawl-tests", "version": "1.0.0" },
            }),
        );
        client.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        client
    }

    /// Sends a request and waits for the answer that carries its id.
    pub fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        loop {
            let mut line = String::new();
            let read = self
                .output
                .read_line(&mut line)
                .expect("the server output is readable");
            assert!(
                read > 0,
                "the server closed its output before answering {method}"
            );
            let message: Value = serde_json::from_str(&line).expect("the server writes JSON lines");
            if message["id"] == json!(id) {
                return message;
            }
        }
    }

    pub fn call(&mut self, tool: &str, arguments: Value) -> ToolAnswer {
        let answer = self.request(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        );
        let result = &answer["result"];
        assert!(
            result.is_object(),
            "{tool} was not answered with a result: {answer}"
        );
        ToolAnswer {
            text: result["content"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            is_error: result["isError"].as_bool().unwrap_or(false),
        }
    }

    fn send(&mut self, message: &Value) {
        let input = self.input.as_mut().expect("the server input is open");
        writeln!(input, "{message}").expect("the server input is writable");
        input.flush().expect("the server input is flushed");
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // Closing its input lets the server quit the Chrome it may have started; killed
        // at once, it would leave that Chrome running after the tests.
        drop(self.input.take());
        let patience = Instant::now() + Duration::from_secs(10);
        while Instant::now() < patience {
            if matches!(self.process.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        // It did not stop by itself; either way it must not outlive the test.
        let _killed = self.process.kill();
        let _reaped = self.process.wait();
    }
}
