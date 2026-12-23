//! `dst debug`: the Destrier debugger, an adapter speaking the Debug Adapter
//! Protocol (DAP) on standard input and output, so that editors (VS Code,
//! Neovim's nvim-dap, Helix, Zed...) can run a program under it.
//!
//! On `launch` it builds the program with debugger probes (`dst build` with
//! `DESTRIER_PROBES=debug`, see `crate::probes`): a call before each line of
//! code of the program's own files, statements run in order, as written,
//! and every binding kept until its scope ends so that it can be shown. The
//! program then runs with `DESTRIER_DEBUG` naming a Unix socket where this
//! adapter listens (on Windows `tcp:<port>`, on the loopback address); the runtime's side of the protocol is described in
//! `runtime/runtime.c` (Probes). What the program prints comes to the
//! editor as output events.
//!
//! Supported: line breakpoints, with a condition, a hit count or a message
//! to log, continue, step over, step in, step out, pause, stop on entry, the
//! call stack, and the bindings of the innermost frame with what is in them,
//! also in watches and on hover (see `crate::debug_values`).
//!
//! The program knows only which lines to stop at. At each stop there, the
//! thread that reads what it sends (`listen`) decides whether the editor
//! hears of it, or the program goes on (`skip`).

use crate::debug_values::{Expression, Part, Tree, Value as Held, message};
use crate::stable::HashMap;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
#[cfg(not(unix))]
pub use std::net::{TcpListener as DebugListener, TcpStream as DebugStream};
#[cfg(unix)]
pub use std::os::unix::net::{UnixListener as DebugListener, UnixStream as DebugStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

type Error = Box<dyn std::error::Error + Send + Sync>;

/// The table of lines of code written next to the program the debugger
/// builds: one line per probe, `file<TAB>line<TAB>function`, the file as an
/// absolute path when it exists.
pub fn lines_table(program: &crate::syntax::Program, source: &crate::source::SourceMap) -> String {
    let lines = crate::probes::Lines::of(program, source);
    let mut text = String::new();
    for ((file, line), function) in lines.lines.iter().zip(&lines.functions) {
        let name = &source.files[*file].name;
        let path = std::fs::canonicalize(name)
            .map(|path| crate::source::shown_path(&path))
            .unwrap_or_else(|_| name.clone());
        text.push_str(&format!("{path}\t{line}\t{function}\n"));
    }
    text
}

/// A line of code: where a probe is.
#[derive(Clone)]
pub struct Probe {
    pub file: String,
    pub line: usize,
    pub function: String,
}

/// What the program sent at its last stop.
#[derive(Default, Clone)]
struct Stop {
    thread: i64,
    /// Probes, innermost first.
    frames: Vec<usize>,
    variables: Tree,
}

/// A breakpoint as the editor set it.
struct Breakpoint {
    probe: usize,
    condition: Option<Expression>,
    count: Option<Count>,
    log: Option<Vec<Part>>,
    hits: u64,
}

/// Which times a breakpoint is reached to stop at: `5`, `>= 5`, `% 5`.
struct Count {
    operator: String,
    number: u64,
}

impl Count {
    fn read(text: &str) -> Result<Count, String> {
        let text = text.trim();
        let digits = text
            .find(|next: char| next.is_ascii_digit())
            .unwrap_or(text.len());
        let (operator, number) = text.split_at(digits);
        let operator = operator.trim();
        match number.trim().parse() {
            Ok(number)
                if number > 0 && ["", "=", "==", ">", ">=", "<", "<=", "%"].contains(&operator) =>
            {
                Ok(Count {
                    operator: operator.to_string(),
                    number,
                })
            }
            _ => Err(format!(
                "`{text}` is not a hit count: write `5`, `>= 5` or `% 5`"
            )),
        }
    }

    fn takes(&self, hits: u64) -> bool {
        match self.operator.as_str() {
            ">" => hits > self.number,
            ">=" => hits >= self.number,
            "<" => hits < self.number,
            "<=" => hits <= self.number,
            "%" => hits.is_multiple_of(self.number),
            _ => hits == self.number,
        }
    }
}

impl Breakpoint {
    /// Reads one of a `setBreakpoints` request, or says what is wrong with
    /// its condition, its count or its message.
    fn read(asked: &Value, probe: usize) -> Result<Breakpoint, String> {
        let text = |name: &str| {
            asked[name]
                .as_str()
                .filter(|text| !text.trim().is_empty())
                .map(str::to_string)
        };
        Ok(Breakpoint {
            probe,
            condition: text("condition")
                .map(|text| Expression::read(&text))
                .transpose()?,
            count: text("hitCondition")
                .map(|text| Count::read(&text))
                .transpose()?,
            log: text("logMessage").map(|text| message(&text)).transpose()?,
            hits: 0,
        })
    }

    /// The program is at this breakpoint: whether it stops there. Logs its
    /// message, when it has one, instead of stopping.
    fn reached(&mut self, variables: &Tree, sender: &Sender) -> bool {
        let holds = match self.condition.as_ref().map(|one| variables.truth(one)) {
            None => true,
            Some(Ok(holds)) => holds,
            // Stops, so that a mistake in a condition is seen.
            Some(Err(problem)) => {
                sender.output("console", &format!("breakpoint's condition: {problem}\n"));
                true
            }
        };
        if !holds {
            return false;
        }
        self.hits += 1;
        if self
            .count
            .as_ref()
            .is_some_and(|count| !count.takes(self.hits))
        {
            return false;
        }
        match &self.log {
            Some(parts) => {
                sender.output("console", &format!("{}\n", variables.message(parts)));
                false
            }
            None => true,
        }
    }
}

/// The breakpoints of each file.
type Breakpoints = Arc<Mutex<HashMap<String, Vec<Breakpoint>>>>;

/// Sends DAP messages, from any thread.
#[derive(Clone)]
struct Sender {
    output: Arc<Mutex<(std::io::Stdout, i64)>>,
}

impl Sender {
    fn send(&self, mut message: Value) {
        let mut output = self.output.lock().expect("DAP output");
        output.1 += 1;
        message["seq"] = json!(output.1);
        let body = message.to_string();
        let _ = write!(output.0, "Content-Length: {}\r\n\r\n{body}", body.len());
        let _ = output.0.flush();
    }

    fn event(&self, event: &str, body: Value) {
        self.send(json!({"type": "event", "event": event, "body": body}));
    }

    fn respond(&self, request: &Value, body: Value) {
        self.send(json!({
            "type": "response",
            "request_seq": request["seq"],
            "command": request["command"],
            "success": true,
            "body": body,
        }));
    }

    fn fail(&self, request: &Value, message: &str) {
        self.send(json!({
            "type": "response",
            "request_seq": request["seq"],
            "command": request["command"],
            "success": false,
            "message": message,
        }));
    }

    fn output(&self, category: &str, text: &str) {
        self.event("output", json!({"category": category, "output": text}));
    }
}

/// The program being debugged.
struct Session {
    probes: Vec<Probe>,
    child: Child,
    socket: DebugStream,
    stop: Arc<Mutex<Stop>>,
    breakpoints: Breakpoints,
    _work: crate::driver::WorkDirectory,
}

impl Session {
    fn command(&mut self, command: &str) {
        let _ = self.socket.write_all(format!("{command}\n").as_bytes());
    }

    fn send_breakpoints(&mut self) {
        let mut all: Vec<String> = self
            .breakpoints
            .lock()
            .expect("breakpoints")
            .values()
            .flatten()
            .map(|breakpoint| breakpoint.probe.to_string())
            .collect();
        all.sort();
        all.dedup();
        self.command(format!("break {}", all.join(" ")).trim_end());
    }
}

/// Reads one DAP message (`Content-Length` framed) from standard input.
fn read_message(input: &mut impl BufRead) -> Option<Value> {
    let mut length = None;
    loop {
        let mut header = String::new();
        if input.read_line(&mut header).ok()? == 0 {
            return None;
        }
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some(value) = header.strip_prefix("Content-Length:") {
            length = value.trim().parse::<usize>().ok();
        }
    }
    let mut body = vec![0; length?];
    input.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

/// Runs the adapter until the editor disconnects.
pub fn run() -> Result<(), Error> {
    let sender = Sender {
        output: Arc::new(Mutex::new((std::io::stdout(), 0))),
    };
    let stdin = std::io::stdin();
    let mut input = stdin.lock();
    let mut session: Option<Session> = None;
    let mut stop_on_entry = false;
    while let Some(request) = read_message(&mut input) {
        if request["type"] != "request" {
            continue;
        }
        let arguments = &request["arguments"];
        match request["command"].as_str().unwrap_or("") {
            "initialize" => sender.respond(
                &request,
                json!({
                    "supportsConfigurationDoneRequest": true,
                    "supportsTerminateRequest": true,
                    "supportsEvaluateForHovers": true,
                    "supportsConditionalBreakpoints": true,
                    "supportsHitConditionalBreakpoints": true,
                    "supportsLogPoints": true,
                }),
            ),
            "launch" => {
                stop_on_entry = arguments["stopOnEntry"].as_bool().unwrap_or(false);
                match launch(arguments, &sender) {
                    Ok(started) => {
                        session = Some(started);
                        sender.respond(&request, json!({}));
                        // The editor sends its breakpoints after this.
                        sender.event("initialized", json!({}));
                    }
                    Err(message) => {
                        sender.fail(&request, &message);
                        sender.event("terminated", json!({}));
                    }
                }
            }
            "setBreakpoints" => {
                let path = arguments["source"]["path"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                let path = canonical(&path);
                let wanted = arguments["breakpoints"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let Some(session) = session.as_mut() else {
                    let unverified: Vec<Value> = wanted
                        .iter()
                        .map(|asked| json!({"verified": false, "line": asked["line"]}))
                        .collect();
                    sender.respond(&request, json!({"breakpoints": unverified}));
                    continue;
                };
                let mut answered = Vec::new();
                let mut breakpoints = Vec::new();
                for asked in wanted {
                    let line = asked["line"].as_u64().unwrap_or(0) as usize;
                    // A line that is not code stops at the next line of code
                    // of the file.
                    let found = session
                        .probes
                        .iter()
                        .enumerate()
                        .filter(|(_, probe)| probe.file == path && probe.line >= line)
                        .min_by_key(|(_, probe)| probe.line);
                    match found {
                        Some((number, probe)) => match Breakpoint::read(&asked, number) {
                            Ok(breakpoint) => {
                                breakpoints.push(breakpoint);
                                answered.push(json!({"verified": true, "line": probe.line}));
                            }
                            Err(problem) => answered.push(json!({
                                "verified": false,
                                "line": probe.line,
                                "message": problem,
                            })),
                        },
                        None => answered.push(json!({
                            "verified": false,
                            "line": line,
                            "message": "no code on or after this line",
                        })),
                    }
                }
                session
                    .breakpoints
                    .lock()
                    .expect("breakpoints")
                    .insert(path, breakpoints);
                session.send_breakpoints();
                sender.respond(&request, json!({"breakpoints": answered}));
            }
            "configurationDone" => {
                sender.respond(&request, json!({}));
                if let Some(session) = session.as_mut() {
                    if stop_on_entry {
                        session.command("pause");
                    }
                    session.command("run");
                }
            }
            "threads" => {
                let thread = session
                    .as_ref()
                    .map(|session| session.stop.lock().expect("stop").thread)
                    .filter(|thread| *thread > 0)
                    .unwrap_or(1);
                sender.respond(
                    &request,
                    json!({"threads": [{"id": thread, "name": format!("thread {thread}")}]}),
                );
            }
            "stackTrace" => {
                let Some(session) = session.as_ref() else {
                    sender.respond(&request, json!({"stackFrames": [], "totalFrames": 0}));
                    continue;
                };
                let stop = session.stop.lock().expect("stop").clone();
                let frames: Vec<Value> = stop
                    .frames
                    .iter()
                    .enumerate()
                    .filter_map(|(index, probe)| {
                        let probe = session.probes.get(*probe)?;
                        Some(json!({
                            "id": index,
                            "name": probe.function,
                            "source": {
                                "name": Path::new(&probe.file)
                                    .file_name()
                                    .map(|name| name.to_string_lossy().into_owned())
                                    .unwrap_or_default(),
                                "path": probe.file,
                            },
                            "line": probe.line,
                            "column": 1,
                        }))
                    })
                    .collect();
                let total = frames.len();
                sender.respond(
                    &request,
                    json!({"stackFrames": frames, "totalFrames": total}),
                );
            }
            "scopes" => {
                // Only the innermost frame's bindings are known.
                let reference = if arguments["frameId"].as_u64() == Some(0) {
                    1
                } else {
                    0
                };
                sender.respond(
                    &request,
                    json!({"scopes": [{
                        "name": "Bindings",
                        "presentationHint": "locals",
                        "variablesReference": reference,
                        "expensive": false,
                    }]}),
                );
            }
            "variables" => {
                // 1 is the bindings, and what is in the value at a place of
                // the tree is that place and 2.
                let reference = arguments["variablesReference"].as_u64().unwrap_or(0) as usize;
                let stop = session
                    .as_ref()
                    .map(|session| session.stop.lock().expect("stop").clone())
                    .unwrap_or_default();
                let tree = &stop.variables;
                let nothing = Vec::new();
                let places = match reference {
                    0 => &nothing,
                    1 => &tree.roots,
                    held => tree
                        .nodes
                        .get(held - 2)
                        .map_or(&nothing, |node| &node.inside),
                };
                let mut variables: Vec<Value> = places
                    .iter()
                    .map(|place| {
                        let node = &tree.nodes[*place];
                        json!({
                            "name": node.name,
                            "value": tree.shown(*place),
                            "type": node.ty,
                            "variablesReference": reference_to(tree, *place),
                        })
                    })
                    .collect();
                if reference > 1 && tree.nodes.get(reference - 2).is_some_and(|node| node.cut) {
                    variables.push(json!({
                        "name": "…",
                        "value": "more than the debugger shows",
                        "variablesReference": 0,
                    }));
                }
                sender.respond(&request, json!({"variables": variables}));
            }
            "evaluate" => {
                let text = arguments["expression"].as_str().unwrap_or("");
                let stop = session
                    .as_ref()
                    .map(|session| session.stop.lock().expect("stop").clone())
                    .unwrap_or_default();
                let tree = &stop.variables;
                match Expression::read(text).and_then(|expression| tree.value(&expression)) {
                    Ok(value) => {
                        let reference = match value {
                            Held::Held(place) => reference_to(tree, place),
                            _ => 0,
                        };
                        sender.respond(
                            &request,
                            json!({
                                "result": tree.told(&value),
                                "variablesReference": reference,
                            }),
                        );
                    }
                    Err(problem) => sender.fail(&request, &problem),
                }
            }
            command @ ("continue" | "next" | "stepIn" | "stepOut") => {
                if let Some(session) = session.as_mut() {
                    session.command(match command {
                        "continue" => "continue",
                        "next" => "next",
                        "stepIn" => "in",
                        _ => "out",
                    });
                }
                sender.respond(&request, json!({"allThreadsContinued": true}));
            }
            "pause" => {
                if let Some(session) = session.as_mut() {
                    session.command("pause");
                }
                sender.respond(&request, json!({}));
            }
            "terminate" | "disconnect" => {
                if let Some(mut session) = session.take() {
                    let _ = session.child.kill();
                    let _ = session.child.wait();
                }
                sender.respond(&request, json!({}));
                if request["command"] == "disconnect" {
                    return Ok(());
                }
            }
            _ => sender.fail(&request, "not supported"),
        }
    }
    if let Some(mut session) = session {
        let _ = session.child.kill();
    }
    Ok(())
}

/// What a `variables` request asks for to see what is in the value at
/// `place`; 0 when nothing is.
fn reference_to(tree: &Tree, place: usize) -> usize {
    let node = &tree.nodes[place];
    if node.inside.is_empty() && !node.cut {
        0
    } else {
        place + 2
    }
}

fn canonical(path: &str) -> String {
    std::fs::canonicalize(path)
        .map(|path| crate::source::shown_path(&path))
        .unwrap_or_else(|_| path.to_string())
}

/// A program built for the debugger, and its lines of code.
pub type Built = (PathBuf, Vec<Probe>);

/// Builds `program` with debugger probes in `work`, `dst` run in `folder`
/// with the variables `environment`. The program, unless it does not
/// compile, and what `dst` wrote on standard error.
pub fn build(
    program: &str,
    folder: &Path,
    work: &crate::driver::WorkDirectory,
    environment: &[(&str, &Path)],
) -> Result<(Option<Built>, String), String> {
    let executable = work.path.join(if cfg!(windows) {
        "program.exe"
    } else {
        "program"
    });
    let table = work.path.join("lines");
    let dst = std::env::current_exe().map_err(|error| error.to_string())?;
    let built = Command::new(dst)
        .args(["build", program])
        .current_dir(folder)
        .env("DESTRIER_PROBES", "debug")
        .env("DESTRIER_DEV_OUTPUT", &executable)
        .env("DESTRIER_PROBES_LINES", &table)
        .envs(environment.iter().copied())
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cannot run dst build: {error}"))?;
    let errors = String::from_utf8_lossy(&built.stderr).into_owned();
    if !built.status.success() {
        return Ok((None, errors));
    }
    let probes: Vec<Probe> = std::fs::read_to_string(&table)
        .map_err(|error| format!("cannot read the table of lines: {error}"))?
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\t');
            Some(Probe {
                file: parts.next()?.to_string(),
                line: parts.next()?.parse().ok()?,
                function: parts.next()?.to_string(),
            })
        })
        .collect();
    Ok((Some((executable, probes)), errors))
}

/// Builds the program with debugger probes and starts it, stopped until
/// `run`. Errors are the message the editor shows.
fn launch(arguments: &Value, sender: &Sender) -> Result<Session, String> {
    let program = arguments["program"]
        .as_str()
        .ok_or("the launch configuration needs `program`, the .dst file to debug")?;
    let folder = arguments["cwd"]
        .as_str()
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    let work = crate::driver::WorkDirectory::new()
        .map_err(|_| "cannot make a temporary folder for the program".to_string())?;
    sender.output("console", &format!("building {program} for the debugger\n"));
    let (built, errors) = build(program, &folder, &work, &[])?;
    if !errors.is_empty() {
        sender.output("stderr", &errors);
    }
    let (executable, probes) = built.ok_or_else(|| format!("{program} does not compile"))?;

    let (listener, address) = debug_listener(&work.path)
        .map_err(|error| format!("cannot open the debugger's socket: {error}"))?;
    let program_arguments: Vec<String> = arguments["args"]
        .as_array()
        .map(|values| {
            values
                .iter()
                .filter_map(|value| value.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let mut command = Command::new(&executable);
    crate::driver::libraries_beside_dst(&mut command);
    command
        .args(&program_arguments)
        .current_dir(&folder)
        .env("DESTRIER_DEBUG", &address)
        .env("DESTRIER_THREADS", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(variables) = arguments["env"].as_object() {
        for (name, value) in variables {
            if let Some(value) = value.as_str() {
                command.env(name, value);
            }
        }
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot start the program: {error}"))?;
    let mut readers = Vec::new();
    for (stream, category) in [
        (
            child
                .stdout
                .take()
                .map(|out| Box::new(out) as Box<dyn Read + Send>),
            "stdout",
        ),
        (
            child
                .stderr
                .take()
                .map(|err| Box::new(err) as Box<dyn Read + Send>),
            "stderr",
        ),
    ] {
        let Some(mut stream) = stream else { continue };
        let sender = sender.clone();
        readers.push(std::thread::spawn(move || {
            let mut buffer = [0u8; 8192];
            while let Ok(count) = stream.read(&mut buffer) {
                if count == 0 {
                    break;
                }
                sender.output(category, &String::from_utf8_lossy(&buffer[..count]));
            }
        }));
    }
    let socket = accept(&listener, &mut child)?;
    let stop = Arc::new(Mutex::new(Stop::default()));
    let reader = socket
        .try_clone()
        .map_err(|error| format!("cannot read the debugger's socket: {error}"))?;
    let breakpoints = Breakpoints::default();
    {
        let stop = stop.clone();
        let sender = sender.clone();
        let breakpoints = breakpoints.clone();
        std::thread::spawn(move || listen(reader, stop, breakpoints, sender, readers));
    }
    Ok(Session {
        probes,
        child,
        socket,
        stop,
        breakpoints,
        _work: work,
    })
}

/// Where the program reaches this adapter: a Unix socket in `folder`, and
/// the path the program is given.
#[cfg(unix)]
pub fn debug_listener(folder: &Path) -> std::io::Result<(DebugListener, std::ffi::OsString)> {
    let address = folder.join("debug.socket");
    Ok((DebugListener::bind(&address)?, address.into_os_string()))
}

/// On Windows: a port on the loopback address, given as `tcp:<port>`.
#[cfg(not(unix))]
pub fn debug_listener(_folder: &Path) -> std::io::Result<(DebugListener, std::ffi::OsString)> {
    let listener = DebugListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    Ok((listener, format!("tcp:{port}").into()))
}

/// Waits for the program to connect, or to end before it does.
pub fn accept(listener: &DebugListener, child: &mut Child) -> Result<DebugStream, String> {
    listener
        .set_nonblocking(true)
        .map_err(|error| error.to_string())?;
    loop {
        match listener.accept() {
            Ok((socket, _)) => {
                socket
                    .set_nonblocking(false)
                    .map_err(|error| error.to_string())?;
                return Ok(socket);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if let Ok(Some(status)) = child.try_wait() {
                    return Err(format!("the program ended before it started ({status})"));
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(error) => return Err(format!("the program could not connect: {error}")),
        }
    }
}

/// Reads what the program sends: a stop at a time, then the end of the
/// program, which closes the socket; `readers` forward its output.
fn listen(
    socket: DebugStream,
    stop: Arc<Mutex<Stop>>,
    breakpoints: Breakpoints,
    sender: Sender,
    readers: Vec<std::thread::JoinHandle<()>>,
) {
    let mut answers = socket.try_clone().ok();
    let mut reader = BufReader::new(socket);
    let mut current = Stop::default();
    let mut reason = String::new();
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let text = line.trim_end_matches(['\n', '\r']);
        if let Some(rest) = text.strip_prefix("stop ") {
            let mut parts = rest.split(' ');
            reason = parts.next().unwrap_or("step").to_string();
            current = Stop {
                thread: parts.next().and_then(|id| id.parse().ok()).unwrap_or(1),
                ..Stop::default()
            };
        } else if let Some(probe) = text.strip_prefix("frame ") {
            if let Ok(probe) = probe.parse() {
                current.frames.push(probe);
            }
        } else if let Some(variable) = text.strip_prefix("var ") {
            current.variables.add(variable);
        } else if text == "end" {
            // Every breakpoint of the line counts, and logs.
            let mut stops = false;
            for breakpoint in breakpoints
                .lock()
                .expect("breakpoints")
                .values_mut()
                .flatten()
                .filter(|breakpoint| current.frames.first() == Some(&breakpoint.probe))
            {
                stops |= breakpoint.reached(&current.variables, &sender);
            }
            if reason == "breakpoint" && !stops {
                if let Some(answers) = &mut answers {
                    let _ = answers.write_all(b"skip\n");
                }
                current = Stop::default();
                continue;
            }
            let thread = current.thread;
            *stop.lock().expect("stop") = std::mem::take(&mut current);
            sender.event(
                "stopped",
                json!({
                    "reason": match reason.as_str() {
                        "breakpoint" => "breakpoint",
                        "pause" => "pause",
                        _ => "step",
                    },
                    "threadId": thread,
                    "allThreadsStopped": true,
                }),
            );
        }
    }
    // Everything the program printed comes before the end.
    for reader in readers {
        let _ = reader.join();
    }
    sender.event("terminated", json!({}));
}
