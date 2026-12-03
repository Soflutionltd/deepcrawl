//! `init`: declares this server in the MCP clients of the machine.
//!
//! A client that keeps its servers in a file of its own gets that file edited: what it
//! already holds is kept, in its order, and the file as it was is copied beside it first.
//! Claude Code keeps its servers in a file it rewrites itself while it runs: it is asked
//! through its own command instead.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use clap::{Args, ValueEnum};
use serde_json::{Map, Value, json};
use toml_edit::{Array, DocumentMut, Item, Table, value};

/// The name the server is declared under, in every client.
const NAME: &str = "deepcrawl-mcp";
/// What a client starts: npm fetches the server and keeps it up to date.
const LAUNCHER: &str = "npx";
/// Added to the name of a configuration file for the copy of it as it was.
const BACKUP_SUFFIX: &str = ".before-deepcrawl";

/// The arguments of the launcher. A preview is published under the npm tag `next`:
/// `latest` would start the version before it.
fn launcher_arguments() -> [String; 2] {
    let tag = if env!("CARGO_PKG_VERSION").contains('-') {
        "next"
    } else {
        "latest"
    };
    ["-y".to_owned(), format!("deepcrawl-mcp@{tag}")]
}

#[derive(Debug, Args)]
pub struct InitArguments {
    /// Only this client, found on this machine or not (may be repeated). Without it,
    /// every client found
    #[arg(long = "client", value_enum, value_name = "CLIENT")]
    clients: Vec<Client>,
    /// Say what would change and change nothing
    #[arg(long)]
    dry_run: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Client {
    ClaudeCode,
    ClaudeDesktop,
    Cursor,
    Windsurf,
    Gemini,
    Codex,
}

/// Where a client keeps its servers.
enum Place {
    /// A JSON file, the servers under `mcpServers`.
    Json(PathBuf),
    /// A TOML file, the servers under `mcp_servers`.
    Toml(PathBuf),
    /// A file the client rewrites itself: its own command is asked.
    Command(&'static str),
}

impl Client {
    const ALL: [Self; 6] = [
        Self::ClaudeCode,
        Self::ClaudeDesktop,
        Self::Cursor,
        Self::Windsurf,
        Self::Gemini,
        Self::Codex,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::ClaudeDesktop => "Claude Desktop",
            Self::Cursor => "Cursor",
            Self::Windsurf => "Windsurf",
            Self::Gemini => "Gemini CLI",
            Self::Codex => "Codex",
        }
    }

    fn place(self, machine: &Machine) -> Place {
        let home = &machine.home;
        match self {
            Self::ClaudeCode => Place::Command("claude"),
            Self::ClaudeDesktop => {
                let settings = if cfg!(target_os = "macos") {
                    home.join("Library").join("Application Support")
                } else {
                    home.join(".config")
                };
                Place::Json(settings.join("Claude").join("claude_desktop_config.json"))
            }
            Self::Cursor => Place::Json(home.join(".cursor").join("mcp.json")),
            Self::Windsurf => Place::Json(
                home.join(".codeium")
                    .join("windsurf")
                    .join("mcp_config.json"),
            ),
            Self::Gemini => Place::Json(home.join(".gemini").join("settings.json")),
            Self::Codex => Place::Toml(home.join(".codex").join("config.toml")),
        }
    }

    /// True when the client left a trace on this machine: its folder, or its command.
    fn is_found(self, machine: &Machine) -> bool {
        match self.place(machine) {
            Place::Json(file) | Place::Toml(file) => file.parent().is_some_and(Path::is_dir),
            Place::Command(program) => machine.find(program).is_some(),
        }
    }
}

/// What `init` needs to know of the machine, so that a test can describe another one.
struct Machine {
    home: PathBuf,
    /// The folders commands are looked for in, as the `PATH` variable gives them.
    path: Option<OsString>,
}

impl Machine {
    fn current() -> Result<Self, String> {
        let home = std::env::var_os("HOME")
            .filter(|home| !home.is_empty())
            .ok_or(
                "the HOME variable is not set: the configuration of the clients cannot be found",
            )?;
        Ok(Self {
            home: PathBuf::from(home),
            path: std::env::var_os("PATH"),
        })
    }

    fn find(&self, program: &str) -> Option<PathBuf> {
        std::env::split_paths(self.path.as_ref()?)
            .map(|folder| folder.join(program))
            .find(|candidate| candidate.is_file())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Added,
    Updated,
    AlreadyThere,
}

/// What was done for one client, or would be.
#[derive(Debug, PartialEq, Eq)]
struct Done {
    change: Change,
    /// Where the server is declared, in words a line of the report can end with.
    place: String,
    /// The copy of the file as it was before deepcrawl first changed it.
    kept: Option<PathBuf>,
}

/// Declares the server in the clients asked for and prints one line for each.
pub fn run(arguments: InitArguments) -> ExitCode {
    let machine = match Machine::current() {
        Ok(machine) => machine,
        Err(error) => {
            eprintln!("deepcrawl-mcp: {error}");
            return ExitCode::FAILURE;
        }
    };
    let clients = chosen(&arguments.clients, &machine);
    if clients.is_empty() {
        eprintln!(
            "No MCP client was found on this machine. Name one with --client: {}.",
            client_names().join(", ")
        );
        return ExitCode::FAILURE;
    }
    let mut failed = false;
    let mut changed = false;
    for client in clients {
        match declare(client, &machine, arguments.dry_run) {
            Ok(done) => {
                changed |= done.change != Change::AlreadyThere;
                println!("{}", report(client, &done, arguments.dry_run));
            }
            Err(error) => {
                failed = true;
                eprintln!("{}: nothing changed: {error}", client.label());
            }
        }
    }
    if changed && !arguments.dry_run {
        println!("Restart a client for it to see the deepcrawl tools.");
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn client_names() -> Vec<String> {
    Client::ALL
        .iter()
        .filter_map(|client| client.to_possible_value())
        .map(|name| name.get_name().to_owned())
        .collect()
}

/// The clients named, each once and in the order given; without any, those found.
fn chosen(named: &[Client], machine: &Machine) -> Vec<Client> {
    if named.is_empty() {
        return Client::ALL
            .into_iter()
            .filter(|client| client.is_found(machine))
            .collect();
    }
    let mut clients = Vec::new();
    for client in named {
        if !clients.contains(client) {
            clients.push(*client);
        }
    }
    clients
}

fn report(client: Client, done: &Done, dry_run: bool) -> String {
    let label = client.label();
    let place = &done.place;
    let line = match (done.change, dry_run) {
        (Change::AlreadyThere, _) => format!("{label}: already declared in {place}"),
        (Change::Added, false) => format!("{label}: added to {place}"),
        (Change::Added, true) => format!("{label}: would be added to {place}"),
        (Change::Updated, false) => format!("{label}: updated in {place}"),
        (Change::Updated, true) => format!("{label}: would be updated in {place}"),
    };
    match &done.kept {
        Some(kept) => format!(
            "{line} (the file as it was before deepcrawl first changed it: {})",
            kept.display()
        ),
        None => line,
    }
}

fn declare(client: Client, machine: &Machine, dry_run: bool) -> Result<Done, String> {
    match client.place(machine) {
        Place::Json(file) => declare_in_json(&file, dry_run),
        Place::Toml(file) => declare_in_toml(&file, dry_run),
        Place::Command(program) => declare_with_command(program, machine, dry_run),
    }
}

/// The text of a configuration file, or `None` when the client has none yet.
fn read(file: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(file) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("{} could not be read ({error})", file.display())),
    }
}

fn declare_in_json(file: &Path, dry_run: bool) -> Result<Done, String> {
    let before = read(file)?;
    let mut root = match before.as_deref().map(str::trim) {
        None | Some("") => Value::Object(Map::new()),
        // A file with comments is not rewritten: they would be lost.
        Some(text) => serde_json::from_str(text).map_err(|error| {
            format!(
                "{} is not plain JSON ({error}): add the server by hand",
                file.display()
            )
        })?,
    };
    // What would not come back as it is written is not rewritten: a number too large
    // for this program, a key given twice, a character written as an escape.
    if let Some(text) = &before
        && !text.trim().is_empty()
        && serde_json::to_string(&root).ok() != Some(without_layout(text))
    {
        return Err(format!(
            "{} holds something that would not be written back as it is (a very large number, a key given twice or an escaped character): add the server by hand",
            file.display()
        ));
    }
    let Value::Object(settings) = &mut root else {
        return Err(format!("{} does not hold a JSON object", file.display()));
    };
    let servers = settings
        .entry("mcpServers")
        .or_insert_with(|| Value::Object(Map::new()));
    let Value::Object(servers) = servers else {
        return Err(format!("mcpServers is not an object in {}", file.display()));
    };
    let command = json!(LAUNCHER);
    let arguments = json!(launcher_arguments());
    let change = match servers.get_mut(NAME) {
        // What else the entry holds, its environment for one, is the user's own.
        Some(Value::Object(entry)) => {
            if entry.get("command") == Some(&command) && entry.get("args") == Some(&arguments) {
                Change::AlreadyThere
            } else {
                entry.insert("command".to_owned(), command);
                entry.insert("args".to_owned(), arguments);
                Change::Updated
            }
        }
        Some(other) => {
            *other = json!({ "command": command, "args": arguments });
            Change::Updated
        }
        None => {
            servers.insert(
                NAME.to_owned(),
                json!({ "command": command, "args": arguments }),
            );
            Change::Added
        }
    };
    let text = serde_json::to_string_pretty(&root)
        .map_err(|error| format!("the configuration could not be written out ({error})"))?;
    finish(file, change, &format!("{text}\n"), dry_run)
}

/// JSON without the spaces and line breaks between its values.
fn without_layout(json: &str) -> String {
    let mut compact = String::with_capacity(json.len());
    let mut in_string = false;
    let mut escaped = false;
    for character in json.chars() {
        if in_string {
            compact.push(character);
            match character {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => in_string = false,
                _ => {}
            }
        } else if !character.is_ascii_whitespace() {
            in_string = character == '"';
            compact.push(character);
        }
    }
    compact
}

fn declare_in_toml(file: &Path, dry_run: bool) -> Result<Done, String> {
    let before = read(file)?;
    let mut document: DocumentMut =
        before
            .as_deref()
            .unwrap_or_default()
            .parse()
            .map_err(|error| {
                format!(
                    "{} is not valid TOML ({error}): add the server by hand",
                    file.display()
                )
            })?;
    let servers = document.entry("mcp_servers").or_insert_with(|| {
        // Written as `[mcp_servers.<name>]` tables, without an empty one above them.
        let mut servers = Table::new();
        servers.set_implicit(true);
        Item::Table(servers)
    });
    let Some(servers) = servers.as_table_like_mut() else {
        return Err(format!("mcp_servers is not a table in {}", file.display()));
    };
    let arguments = launcher_arguments();
    let listed = || arguments.iter().map(String::as_str).collect::<Array>();
    let fresh = || {
        let mut entry = Table::new();
        entry.insert("command", value(LAUNCHER));
        entry.insert("args", value(listed()));
        Item::Table(entry)
    };
    let change = match servers.get_mut(NAME) {
        None => {
            servers.insert(NAME, fresh());
            Change::Added
        }
        Some(entry) => match entry.as_table_like_mut() {
            Some(entry) => {
                let same_command = entry.get("command").and_then(Item::as_str) == Some(LAUNCHER);
                let same_arguments =
                    entry
                        .get("args")
                        .and_then(Item::as_array)
                        .is_some_and(|given| {
                            given
                                .iter()
                                .map(|argument| argument.as_str())
                                .eq(arguments.iter().map(|argument| Some(argument.as_str())))
                        });
                if same_command && same_arguments {
                    Change::AlreadyThere
                } else {
                    entry.insert("command", value(LAUNCHER));
                    entry.insert("args", value(listed()));
                    Change::Updated
                }
            }
            None => {
                *entry = fresh();
                Change::Updated
            }
        },
    };
    finish(file, change, &document.to_string(), dry_run)
}

/// Writes the file when something changed and this is not a trial run.
fn finish(file: &Path, change: Change, text: &str, dry_run: bool) -> Result<Done, String> {
    let kept = if change == Change::AlreadyThere || dry_run {
        None
    } else {
        store(file, text)?
    };
    Ok(Done {
        change,
        place: file.display().to_string(),
        kept,
    })
}

/// Replaces the file in one step, after copying it as it was. Returns that copy.
fn store(file: &Path, text: &str) -> Result<Option<PathBuf>, String> {
    let failed = |what: &str, error: std::io::Error| format!("{what} ({error})");
    // A link to a file that is gone would be replaced by a file: left to the user.
    if !file.exists() && file.symlink_metadata().is_ok() {
        return Err("it is a link to a file that does not exist".to_owned());
    }
    // A configuration kept elsewhere and linked from here is written where it really is.
    let target = if file.exists() {
        std::fs::canonicalize(file)
            .map_err(|error| failed("the file could not be located", error))?
    } else {
        if let Some(folder) = file.parent() {
            std::fs::create_dir_all(folder)
                .map_err(|error| failed("its folder could not be created", error))?;
        }
        file.to_owned()
    };
    let name = target
        .file_name()
        .ok_or("the file has no name")?
        .to_string_lossy()
        .into_owned();
    let existing = std::fs::metadata(&target).ok();
    let kept = match &existing {
        Some(_) => {
            let copy = target.with_file_name(format!("{name}{BACKUP_SUFFIX}"));
            // An earlier run already kept the file as the user had it: that copy stays.
            if !copy.exists() {
                std::fs::copy(&target, &copy)
                    .map_err(|error| failed("the file could not be copied first", error))?;
            }
            Some(copy)
        }
        None => None,
    };
    let draft = target.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let written = (|| {
        let mut draft_file = std::fs::File::create(&draft)?;
        // Before a byte is in it: a configuration only its owner may read stays so.
        if let Some(existing) = &existing {
            draft_file.set_permissions(existing.permissions())?;
        }
        draft_file.write_all(text.as_bytes())?;
        draft_file.sync_all()?;
        std::fs::rename(&draft, &target)
    })();
    if let Err(error) = written {
        // The draft is not left behind; the file itself was not touched.
        let _ = std::fs::remove_file(&draft);
        return Err(failed("the file could not be written", error));
    }
    Ok(kept)
}

fn declare_with_command(
    program: &'static str,
    machine: &Machine,
    dry_run: bool,
) -> Result<Done, String> {
    let executable = machine.find(program).ok_or_else(|| {
        format!("the {program} command was not found in the folders of the PATH variable")
    })?;
    let unusable = |error: std::io::Error| format!("{program} could not be started ({error})");
    let known = Command::new(&executable)
        .args(["mcp", "get", NAME])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(unusable)?
        .success();
    let done = |change| Done {
        change,
        place: format!("its user configuration, by {program} mcp add"),
        kept: None,
    };
    if known {
        return Ok(done(Change::AlreadyThere));
    }
    if dry_run {
        return Ok(done(Change::Added));
    }
    let run = Command::new(&executable)
        .args(["mcp", "add", "--scope", "user", NAME, "--", LAUNCHER])
        .args(launcher_arguments())
        .stdin(Stdio::null())
        .output()
        .map_err(unusable)?;
    if !run.status.success() {
        let said = [run.stderr, run.stdout].concat();
        let said = String::from_utf8_lossy(&said);
        let reason = said.lines().map(str::trim).find(|line| !line.is_empty());
        return Err(format!(
            "{program} mcp add refused ({})",
            reason.unwrap_or("without a reason")
        ));
    }
    Ok(done(Change::Added))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A machine whose home is a new folder, removed when the test ends.
    struct Home(Machine);

    impl Home {
        fn new(test: &str) -> Self {
            let home = std::env::temp_dir()
                .join(format!("deepcrawl-init-test-{}-{test}", std::process::id()));
            let _ = std::fs::remove_dir_all(&home);
            std::fs::create_dir_all(&home).expect("the folder is created");
            Self(Machine { home, path: None })
        }

        fn file(&self, client: Client) -> PathBuf {
            match client.place(&self.0) {
                Place::Json(file) | Place::Toml(file) => file,
                Place::Command(_) => panic!("{} has no file", client.label()),
            }
        }

        fn write(&self, client: Client, text: &str) -> PathBuf {
            let file = self.file(client);
            std::fs::create_dir_all(file.parent().expect("the file is in a folder"))
                .expect("the folder is created");
            std::fs::write(&file, text).expect("the file is written");
            file
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0.home);
        }
    }

    fn package() -> String {
        launcher_arguments()[1].clone()
    }

    #[test]
    fn a_client_without_a_file_gets_one_with_the_server_alone() {
        let home = Home::new("new");
        let done = declare(Client::Cursor, &home.0, false).expect("the server is declared");
        assert_eq!(done.change, Change::Added);
        assert_eq!(done.kept, None);
        let written: Value = serde_json::from_str(
            &std::fs::read_to_string(home.file(Client::Cursor)).expect("the file is there"),
        )
        .expect("the file is JSON");
        assert_eq!(
            written,
            json!({ "mcpServers": { "deepcrawl-mcp": { "command": "npx", "args": ["-y", package()] } } })
        );
    }

    #[test]
    fn what_a_file_already_holds_is_kept_in_its_order_and_copied_first() {
        let home = Home::new("kept");
        let before = "{\n  \"theme\": \"dark\",\n  \"mcpServers\": {\n    \"zebra\": {\n      \"command\": \"zebra\"\n    },\n    \"alpha\": {\n      \"url\": \"https://example.com/mcp\"\n    }\n  },\n  \"last\": true\n}\n";
        let file = home.write(Client::Gemini, before);
        let done = declare(Client::Gemini, &home.0, false).expect("the server is declared");
        assert_eq!(done.change, Change::Added);
        let after = std::fs::read_to_string(&file).expect("the file is there");
        let position = |key: &str| after.find(key).unwrap_or_else(|| panic!("{key} is gone"));
        assert!(position("\"theme\"") < position("\"mcpServers\""));
        assert!(position("\"zebra\"") < position("\"alpha\""));
        assert!(position("\"alpha\"") < position("\"deepcrawl-mcp\""));
        assert!(position("\"deepcrawl-mcp\"") < position("\"last\""));
        let kept = done.kept.expect("the file as it was is kept");
        assert_eq!(
            std::fs::read_to_string(kept).expect("the copy is there"),
            before
        );
    }

    #[test]
    fn a_second_run_changes_nothing() {
        let home = Home::new("twice");
        declare(Client::Windsurf, &home.0, false).expect("the server is declared");
        let file = home.file(Client::Windsurf);
        let first = std::fs::read_to_string(&file).expect("the file is there");
        let again = declare(Client::Windsurf, &home.0, false).expect("the file is read");
        assert_eq!(again.change, Change::AlreadyThere);
        assert_eq!(again.kept, None);
        assert_eq!(
            std::fs::read_to_string(&file).expect("the file is there"),
            first
        );
    }

    #[test]
    fn an_older_entry_is_brought_up_to_date_and_keeps_its_environment() {
        let home = Home::new("update");
        let file = home.write(
            Client::Cursor,
            r#"{"mcpServers":{"deepcrawl-mcp":{"command":"node","args":["old.js"],"env":{"DEEPCRAWL_PROXY":"http://proxy.example:8080"}}}}"#,
        );
        let done = declare(Client::Cursor, &home.0, false).expect("the server is declared");
        assert_eq!(done.change, Change::Updated);
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(file).expect("the file is there"))
                .expect("the file is JSON");
        assert_eq!(
            written["mcpServers"]["deepcrawl-mcp"],
            json!({ "command": "npx", "args": ["-y", package()], "env": { "DEEPCRAWL_PROXY": "http://proxy.example:8080" } })
        );
    }

    #[test]
    fn a_file_that_is_not_plain_json_is_left_as_it_is() {
        let home = Home::new("comments");
        for before in [
            "{\n  // my servers\n  \"mcpServers\": {}\n}\n",
            "[1, 2]",
            r#"{"mcpServers": "none"}"#,
        ] {
            let file = home.write(Client::Cursor, before);
            let refusal = declare(Client::Cursor, &home.0, false);
            assert!(refusal.is_err(), "{before}: {refusal:?}");
            assert_eq!(
                std::fs::read_to_string(&file).expect("the file is there"),
                before
            );
            assert!(!file.with_file_name("mcp.json.before-deepcrawl").exists());
        }
    }

    #[test]
    fn a_file_that_would_not_be_written_back_as_it_is_is_left_alone() {
        let home = Home::new("faithful");
        for before in [
            r#"{"limit": 18446744073709551617, "mcpServers": {}}"#,
            r#"{"key": 1, "key": 2}"#,
            r#"{"name": "caf\u00e9"}"#,
        ] {
            let file = home.write(Client::Cursor, before);
            let refusal = declare(Client::Cursor, &home.0, false);
            assert!(
                refusal
                    .as_ref()
                    .is_err_and(|error| error.contains("would not be written back")),
                "{before}: {refusal:?}"
            );
            assert_eq!(
                std::fs::read_to_string(&file).expect("the file is there"),
                before
            );
        }
        // Layout alone is no obstacle, nor a quote or a brace inside a string.
        home.write(
            Client::Cursor,
            "{\n\t\"note\": \"a \\\"quoted\\\" { brace }, kept\",\n\t\"ratio\": 1.5,\n\t\"on\": true\n}\n",
        );
        let done = declare(Client::Cursor, &home.0, false).expect("the server is declared");
        assert_eq!(done.change, Change::Added);
    }

    #[test]
    fn a_trial_run_says_what_would_change_and_writes_nothing() {
        let home = Home::new("trial");
        let done = declare(Client::Cursor, &home.0, true).expect("the file is read");
        assert_eq!(done.change, Change::Added);
        assert!(!home.file(Client::Cursor).exists());
        assert!(report(Client::Cursor, &done, true).starts_with("Cursor: would be added to "));

        let before = r#"{"mcpServers":{}}"#;
        let file = home.write(Client::Gemini, before);
        declare(Client::Gemini, &home.0, true).expect("the file is read");
        assert_eq!(
            std::fs::read_to_string(file).expect("the file is there"),
            before
        );
    }

    #[test]
    fn the_codex_file_keeps_its_comments_and_gets_a_table() {
        let home = Home::new("codex");
        let before = "# my settings\nmodel = \"example\"\n\n[mcp_servers.other]\ncommand = \"other\" # kept\n";
        let file = home.write(Client::Codex, before);
        let done = declare(Client::Codex, &home.0, false).expect("the server is declared");
        assert_eq!(done.change, Change::Added);
        let after = std::fs::read_to_string(&file).expect("the file is there");
        assert!(after.starts_with(before), "{after}");
        assert!(
            after.ends_with(&format!(
                "[mcp_servers.deepcrawl-mcp]\ncommand = \"npx\"\nargs = [\"-y\", \"{}\"]\n",
                package()
            )),
            "{after}"
        );
        let again = declare(Client::Codex, &home.0, false).expect("the file is read");
        assert_eq!(again.change, Change::AlreadyThere);
    }

    #[test]
    fn a_new_codex_file_holds_the_table_alone() {
        let home = Home::new("codex-new");
        declare(Client::Codex, &home.0, false).expect("the server is declared");
        assert_eq!(
            std::fs::read_to_string(home.file(Client::Codex)).expect("the file is there"),
            format!(
                "[mcp_servers.deepcrawl-mcp]\ncommand = \"npx\"\nargs = [\"-y\", \"{}\"]\n",
                package()
            )
        );
    }

    #[test]
    fn only_the_clients_found_are_chosen_unless_some_are_named() {
        let home = Home::new("found");
        assert_eq!(chosen(&[], &home.0), Vec::new());
        home.write(Client::Cursor, "{}");
        std::fs::create_dir_all(home.0.home.join(".codex")).expect("the folder is created");
        assert_eq!(chosen(&[], &home.0), vec![Client::Cursor, Client::Codex]);
        assert_eq!(
            chosen(&[Client::Gemini, Client::Cursor, Client::Gemini], &home.0),
            vec![Client::Gemini, Client::Cursor]
        );
    }

    #[cfg(unix)]
    mod on_unix {
        use std::os::unix::fs::PermissionsExt;

        use super::*;

        #[test]
        fn a_link_to_a_file_that_is_gone_is_left_as_it_is() {
            let home = Home::new("broken-link");
            let link = home.file(Client::Gemini);
            std::fs::create_dir_all(link.parent().expect("the file is in a folder"))
                .expect("the folder is created");
            std::os::unix::fs::symlink(home.0.home.join("gone.json"), &link)
                .expect("the link is made");
            let refusal = declare(Client::Gemini, &home.0, false);
            assert!(
                refusal
                    .as_ref()
                    .is_err_and(|error| error.contains("link to a file that does not exist")),
                "{refusal:?}"
            );
            assert!(
                std::fs::symlink_metadata(&link)
                    .expect("the link is there")
                    .file_type()
                    .is_symlink()
            );
        }

        #[test]
        fn a_file_only_its_owner_may_read_stays_so_and_a_link_stays_a_link() {
            let home = Home::new("private");
            let real = home.0.home.join("dotfiles").join("mcp.json");
            std::fs::create_dir_all(real.parent().expect("the file is in a folder"))
                .expect("the folder is created");
            std::fs::write(&real, "{}").expect("the file is written");
            std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600))
                .expect("the permissions are set");
            let link = home.file(Client::Cursor);
            std::fs::create_dir_all(link.parent().expect("the file is in a folder"))
                .expect("the folder is created");
            std::os::unix::fs::symlink(&real, &link).expect("the link is made");

            declare(Client::Cursor, &home.0, false).expect("the server is declared");
            assert!(
                std::fs::symlink_metadata(&link)
                    .expect("the link is there")
                    .file_type()
                    .is_symlink()
            );
            let written = std::fs::metadata(&real).expect("the file is there");
            assert_eq!(written.permissions().mode() & 0o777, 0o600);
            assert!(
                std::fs::read_to_string(&real)
                    .expect("the file is there")
                    .contains("deepcrawl-mcp")
            );
        }

        /// A stand-in for the `claude` command: it writes down what it was asked, and
        /// knows the server once it was added.
        fn machine_with_claude(home: &Home) -> (Machine, PathBuf) {
            let folder = home.0.home.join("bin");
            std::fs::create_dir_all(&folder).expect("the folder is created");
            let log = home.0.home.join("asked.log");
            let script = format!(
                "#!/bin/sh\necho \"$@\" >> '{log}'\nif [ \"$2\" = get ]; then [ -f '{log}.added' ]; exit $?; fi\nif [ \"$2\" = add ]; then touch '{log}.added'; fi\n",
                log = log.display()
            );
            let program = folder.join("claude");
            std::fs::write(&program, script).expect("the script is written");
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
                .expect("the permissions are set");
            let machine = Machine {
                home: home.0.home.clone(),
                path: Some(folder.into_os_string()),
            };
            (machine, log)
        }

        #[test]
        fn claude_code_is_asked_through_its_own_command_once() {
            let home = Home::new("claude");
            let (machine, log) = machine_with_claude(&home);
            assert!(Client::ClaudeCode.is_found(&machine));

            let trial = declare(Client::ClaudeCode, &machine, true).expect("claude answers");
            assert_eq!(trial.change, Change::Added);
            let done = declare(Client::ClaudeCode, &machine, false).expect("claude answers");
            assert_eq!(done.change, Change::Added);
            let again = declare(Client::ClaudeCode, &machine, false).expect("claude answers");
            assert_eq!(again.change, Change::AlreadyThere);

            let asked = std::fs::read_to_string(log).expect("the log is there");
            assert_eq!(
                asked,
                format!(
                    "mcp get deepcrawl-mcp\nmcp get deepcrawl-mcp\nmcp add --scope user deepcrawl-mcp -- npx -y {}\nmcp get deepcrawl-mcp\n",
                    package()
                )
            );
        }

        #[test]
        fn a_client_whose_command_is_missing_is_said_so() {
            let home = Home::new("no-claude");
            assert!(!Client::ClaudeCode.is_found(&home.0));
            let refusal = declare(Client::ClaudeCode, &home.0, false);
            assert!(
                refusal
                    .as_ref()
                    .is_err_and(|error| error.contains("claude command was not found")),
                "{refusal:?}"
            );
        }
    }
}
