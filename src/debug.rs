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
//! Supported: line breakpoints, continue, step over, step in, step out,
//! pause, stop on entry, the call stack, and the bindings of the innermost
//! frame (as `print` shows them), also on hover.

use crate::stable::HashMap;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
#[cfg(not(unix))]
use std::net::{TcpListener as DebugListener, TcpStream as DebugStream};
#[cfg(unix)]
use std::os::unix::net::{UnixListener as DebugListener, UnixStream as DebugStream};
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
struct Probe {
    file: String,
    line: usize,
    function: String,
}

/// What the program sent at its last stop.
#[derive(Default, Clone)]
struct Stop {
    thread: i64,
    /// Probes, innermost first.
    frames: Vec<usize>,
    /// `(name, type, text)`.
    variables: Vec<(String, String, Option<String>)>,
}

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
    /// Breakpoints by file, as probes.
    breakpoints: HashMap<String, Vec<usize>>,
    _work: crate::driver::WorkDirectory,
}

impl Session {
    fn command(&mut self, command: &str) {
        let _ = self.socket.write_all(format!("{command}\n").as_bytes());
    }

    fn send_breakpoints(&mut self) {
        let mut all: Vec<String> = self
            .breakpoints
            .values()
            .flatten()
            .map(|probe| probe.to_string())
            .collect();
        all.sort();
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
                let wanted: Vec<usize> = arguments["breakpoints"]
                    .as_array()
                    .map(|breakpoints| {
                        breakpoints
                            .iter()
                            .filter_map(|breakpoint| breakpoint["line"].as_u64())
                            .map(|line| line as usize)
                            .collect()
                    })
                    .unwrap_or_default();
                let Some(session) = session.as_mut() else {
                    let unverified: Vec<Value> = wanted
                        .iter()
                        .map(|line| json!({"verified": false, "line": line}))
                        .collect();
                    sender.respond(&request, json!({"breakpoints": unverified}));
                    continue;
                };
                let mut answered = Vec::new();
                let mut probes = Vec::new();
                for line in wanted {
                    // A line that is not code stops at the next line of code
                    // of the file.
                    let found = session
                        .probes
                        .iter()
                        .enumerate()
                        .filter(|(_, probe)| probe.file == path && probe.line >= line)
                        .min_by_key(|(_, probe)| probe.line);
                    match found {
                        Some((number, probe)) => {
                            probes.push(number);
                            answered.push(json!({"verified": true, "line": probe.line}));
                        }
                        None => answered.push(json!({
                            "verified": false,
                            "line": line,
                            "message": "no code on or after this line",
                        })),
                    }
                }
                session.breakpoints.insert(path, probes);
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
                let variables: Vec<Value> = session
                    .as_ref()
                    .filter(|_| arguments["variablesReference"].as_u64() == Some(1))
                    .map(|session| {
                        let stop = session.stop.lock().expect("stop");
                        stop.variables
                            .iter()
                            .map(|(name, ty, text)| {
                                json!({
                                    "name": name,
                                    "value": shown(ty, text),
                                    "type": ty,
                                    "variablesReference": 0,
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                sender.respond(&request, json!({"variables": variables}));
            }
            "evaluate" => {
                let expression = arguments["expression"].as_str().unwrap_or("").trim();
                let found = session.as_ref().and_then(|session| {
                    let stop = session.stop.lock().expect("stop");
                    stop.variables
                        .iter()
                        .find(|(name, _, _)| name == expression)
                        .map(|(_, ty, text)| shown(ty, text))
                });
                match found {
                    Some(result) => {
                        sender.respond(&request, json!({"result": result, "variablesReference": 0}))
                    }
                    None => {
                        sender.fail(&request, "only the names of bindings in scope can be shown")
                    }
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

/// A binding's value as the editor shows it.
fn shown(ty: &str, text: &Option<String>) -> String {
    match text {
        Some(text) if ty == "String" => format!("{text:?}"),
        Some(text) => text.clone(),
        None => format!("<{ty}>"),
    }
}

fn canonical(path: &str) -> String {
    std::fs::canonicalize(path)
        .map(|path| crate::source::shown_path(&path))
        .unwrap_or_else(|_| path.to_string())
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
    let executable = work.path.join(if cfg!(windows) {
        "program.exe"
    } else {
        "program"
    });
    let table = work.path.join("lines");
    let dst = std::env::current_exe().map_err(|error| error.to_string())?;
    sender.output("console", &format!("building {program} for the debugger\n"));
    let built = Command::new(dst)
        .args(["build", program])
        .current_dir(&folder)
        .env("DESTRIER_PROBES", "debug")
        .env("DESTRIER_DEV_OUTPUT", &executable)
        .env("DESTRIER_PROBES_LINES", &table)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cannot run dst build: {error}"))?;
    let errors = String::from_utf8_lossy(&built.stderr);
    if !errors.is_empty() {
        sender.output("stderr", &errors);
    }
    if !built.status.success() {
        return Err(format!("{program} does not compile"));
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
    {
        let stop = stop.clone();
        let sender = sender.clone();
        std::thread::spawn(move || listen(reader, stop, sender, readers));
    }
    Ok(Session {
        probes,
        child,
        socket,
        stop,
        breakpoints: HashMap::default(),
        _work: work,
    })
}

/// Where the program reaches this adapter: a Unix socket in `folder`, and
/// the path the program is given.
#[cfg(unix)]
fn debug_listener(folder: &Path) -> std::io::Result<(DebugListener, std::ffi::OsString)> {
    let address = folder.join("debug.socket");
    Ok((DebugListener::bind(&address)?, address.into_os_string()))
}

/// On Windows: a port on the loopback address, given as `tcp:<port>`.
#[cfg(not(unix))]
fn debug_listener(_folder: &Path) -> std::io::Result<(DebugListener, std::ffi::OsString)> {
    let listener = DebugListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    Ok((listener, format!("tcp:{port}").into()))
}

/// Waits for the program to connect, or to end before it does.
fn accept(listener: &DebugListener, child: &mut Child) -> Result<DebugStream, String> {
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
    sender: Sender,
    readers: Vec<std::thread::JoinHandle<()>>,
) {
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
            let mut parts = variable.splitn(3, '\t');
            let name = unescape(parts.next().unwrap_or(""));
            let ty = unescape(parts.next().unwrap_or(""));
            let value = parts.next().unwrap_or("");
            // A value without a text is sent empty; an empty String is `""`
            // once shown, from its type.
            let value = if value.is_empty() && ty != "String" {
                None
            } else {
                Some(unescape(value))
            };
            current.variables.push((name, ty, value));
        } else if text == "end" {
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

fn unescape(text: &str) -> String {
    let mut result = String::new();
    let mut characters = text.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            result.push(character);
            continue;
        }
        match characters.next() {
            Some('n') => result.push('\n'),
            Some('t') => result.push('\t'),
            Some('r') => result.push('\r'),
            Some(other) => result.push(other),
            None => result.push('\\'),
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_from_the_program_are_unescaped() {
        assert_eq!(unescape("a\\tb\\\\c\\nd"), "a\tb\\c\nd");
    }
}
