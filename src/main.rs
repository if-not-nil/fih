use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

mod builtin;
use crate::complete::ShellHelper;
use rustyline::error::ReadlineError;
use rustyline::history::DefaultHistory;
use rustyline::{CompletionType, Config, Editor};

struct Shell {
    last_appended: usize, //last time histoey got appended
    rl: Editor<ShellHelper, DefaultHistory>,
    table: builtin::Table,
}

impl Shell {
    fn new() -> Self {
        let config = Config::builder()
            .completion_type(CompletionType::List)
            .edit_mode(rustyline::EditMode::Emacs)
            .enable_signals(true)
            .build();

        let mut rl = Editor::with_config(config).unwrap();
        let table = builtin::Table::new();
        let helper = ShellHelper::new(table.clone());
        rl.set_helper(Some(helper));

        Shell {
            rl,
            table,
            last_appended: 0,
        }
    }

    fn append_history_if_needed(&mut self) -> Option<()> {
        let histfile = match std::env::var("HISTFILE") {
            Ok(v) if !v.is_empty() => v,
            _ => return None, // not set
        };

        let history = self.rl.history();
        let total = history.iter().count();

        if self.last_appended >= total {
            return None; // nothing new
        }

        let new_entries = history
            .iter()
            .skip(self.last_appended)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");

        let file = match std::fs::OpenOptions::new()
            .append(true)
            .write(true)
            .create(true)
            .open(&histfile)
        {
            Ok(f) => f,
            Err(_) => return None,
        };

        let mut writer = BufWriter::new(file);

        // always end with newline like bash
        let _ = writer.write(format!("{new_entries}\n").as_bytes());

        self.last_appended = total;
        Some(())
    }
}

fn main() {
    let shell = Arc::new(Mutex::new(Shell::new()));

    // pass shell reference to table
    shell.lock().unwrap().table.set_shell(shell.clone());

    if let Ok(histfile) = std::env::var("HISTFILE") {
        // println!("trying to read history 1");
        let mut sh = shell.lock().unwrap();

        if let Ok(file) = std::fs::File::open(&histfile) {
            // println!("trying to read history on startup");

            use std::io::{BufRead, BufReader};

            for line in BufReader::new(file).lines() {
                if let Ok(entry) = line {
                    // println!("got {entry}");
                    let _ = sh.rl.add_history_entry(entry);
                }
            }

            sh.last_appended = sh.rl.history().iter().count();
        }
    }

    loop {
        let mut sh = shell.lock().unwrap();
        let readline = sh.rl.readline("$ ");
        let line = match readline {
            Ok(line) => line,
            Err(ReadlineError::Interrupted) => {
                continue;
            }
            Err(ReadlineError::Eof) => {
                println!("quitting...");
                sh.append_history_if_needed();
                break;
            }
            Err(err) => {
                println!("readline error: {:?}", err);
                sh.append_history_if_needed();
                break;
            }
        };

        let line = line.trim();
        let raw = line;

        // so that u can paste multiple lines in
        for cmd in raw.split('\n') {
            let cmd = cmd.trim();
            if cmd.is_empty() {
                continue;
            }

            let table = sh.table.clone();
            sh.rl.add_history_entry(cmd).ok();
            drop(sh);

            if let Some(pipeline) = pipeline::Pipeline::parse(cmd) {
                pipeline.execute(&table);
            }

            // reacquire shell lock for next iteration
            sh = shell.lock().unwrap();
        }
    }
}

// rustyline completion helper
mod complete {
    use rustyline::{completion::Completer, highlight::Highlighter, validate::Validator};

    use crate::{builtin, is_executable};
    pub struct ShellHelper {
        table: builtin::Table,
    }

    impl ShellHelper {
        pub fn new(table: builtin::Table) -> Self {
            ShellHelper { table }
        }
    }

    impl rustyline::Helper for ShellHelper {}

    impl rustyline::hint::Hinter for ShellHelper {
        type Hint = String;
    }

    impl Highlighter for ShellHelper {}

    impl Validator for ShellHelper {}

    impl Completer for ShellHelper {
        type Candidate = rustyline::completion::Pair;

        fn complete(
            &self,
            line: &str,
            pos: usize,
            _ctx: &rustyline::Context<'_>,
        ) -> rustyline::Result<(usize, Vec<Self::Candidate>)> {
            let line = &line[..pos];

            let start = line
                .rfind(|c: char| c.is_whitespace())
                .map(|i| i + 1)
                .unwrap_or(0);

            let prefix = &line[start..];
            let mut candidates = Vec::new();

            // builtins
            for cmd in self.table.map.keys() {
                if cmd.starts_with(prefix) {
                    candidates.push(rustyline::completion::Pair {
                        display: cmd.clone(),
                        replacement: format!("{} ", cmd.clone()),
                    });
                }
            }

            // executables in PATH
            if let Ok(path_env) = std::env::var("PATH") {
                for dir in std::env::split_paths(&path_env) {
                    if let Ok(entries) = std::fs::read_dir(dir) {
                        for entry in entries.flatten() {
                            if let Ok(name) = entry.file_name().into_string() {
                                if name.starts_with(prefix) && is_executable(&entry.path()) {
                                    candidates.push(rustyline::completion::Pair {
                                        display: name.clone(),
                                        replacement: format!("{} ", name),
                                    });
                                }
                            }
                        }
                    }
                }
            }

            // file paths in / and ~
            if prefix.contains('/') || prefix.starts_with('~') {
                let expanded_prefix = if let Some(rest) = prefix.strip_prefix("~/") {
                    let mut home = std::env::home_dir().unwrap_or_default();
                    home.push(rest);
                    home
                } else if prefix == "~" {
                    std::env::home_dir().unwrap_or_default()
                } else {
                    std::path::PathBuf::from(prefix)
                };

                let (dir, file_prefix) = if expanded_prefix.to_str().unwrap_or("").ends_with('/') {
                    (expanded_prefix.clone(), "")
                } else {
                    let parent = expanded_prefix
                        .parent()
                        .unwrap_or(std::path::Path::new("."));
                    let name = expanded_prefix
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("");
                    (parent.to_path_buf(), name)
                };

                if let Ok(entries) = std::fs::read_dir(&dir) {
                    for entry in entries.flatten() {
                        if let Ok(name) = entry.file_name().into_string() {
                            if name.starts_with(file_prefix) {
                                let mut full_path =
                                    prefix[..prefix.len() - file_prefix.len()].to_string();
                                full_path.push_str(&name);

                                if entry.path().is_dir() {
                                    full_path.push('/');
                                }

                                candidates.push(rustyline::completion::Pair {
                                    display: name,
                                    replacement: full_path,
                                });
                            }
                        }
                    }
                }
            }

            candidates.sort_by(|a, b| a.display.cmp(&b.display));
            candidates.dedup_by(|a, b| a.display == b.display);

            Ok((start, candidates))
        }
    }
}

mod exec {
    use super::*;
    use std::fs::OpenOptions;
    use std::path::PathBuf;

    #[derive(Clone)]
    pub enum RedirectMode {
        Truncate,
        Append,
    }

    #[derive(Clone)]
    pub struct Spec {
        pub cmd: String,
        pub args: Vec<String>,
        pub stdout: Option<(PathBuf, RedirectMode)>,
        pub stderr: Option<(PathBuf, RedirectMode)>,
    }

    pub fn open_file(path: &Path, mode: RedirectMode) -> std::io::Result<std::fs::File> {
        let mut opt = OpenOptions::new();
        opt.write(true).create(true);
        match mode {
            RedirectMode::Truncate => opt.truncate(true),
            RedirectMode::Append => opt.append(true),
        };
        opt.open(path)
    }

    pub fn parse_command(line: &str) -> Option<Spec> {
        let tokens = shlex::split(line)?;
        let mut cmd = None;
        let mut args = Vec::new();
        let mut stdout = None;
        let mut stderr = None;

        let mut i = 0;
        while i < tokens.len() {
            match tokens[i].as_str() {
                ">" | "1>" => {
                    if i + 1 >= tokens.len() {
                        return None;
                    }
                    stdout = Some((tokens[i + 1].clone().into(), RedirectMode::Truncate));
                    i += 2;
                }
                ">>" | "1>>" => {
                    if i + 1 >= tokens.len() {
                        return None;
                    }
                    stdout = Some((tokens[i + 1].clone().into(), RedirectMode::Append));
                    i += 2;
                }
                "2>" => {
                    if i + 1 >= tokens.len() {
                        return None;
                    }
                    stderr = Some((tokens[i + 1].clone().into(), RedirectMode::Truncate));
                    i += 2;
                }
                "2>>" => {
                    if i + 1 >= tokens.len() {
                        return None;
                    }
                    stderr = Some((tokens[i + 1].clone().into(), RedirectMode::Append));
                    i += 2;
                }
                tok => {
                    if cmd.is_none() {
                        cmd = Some(tok.to_string());
                    } else {
                        args.push(tok.to_string());
                    }
                    i += 1;
                }
            }
        }

        Some(Spec {
            cmd: cmd?,
            args,
            stdout,
            stderr,
        })
    }
}

mod command {
    use super::builtin::Table;

    pub enum Command {
        Builtin(String),
        External(std::path::PathBuf),
    }

    impl Command {
        pub fn find(cmd: String, table: &Table) -> Option<Self> {
            if table.map.contains_key(&cmd) {
                return Some(Command::Builtin(cmd));
            }
            if cmd.contains('/') {
                let path = std::path::PathBuf::from(&cmd);
                if path.is_file() && super::is_executable(&path) {
                    return Some(Command::External(path));
                }
                return None;
            }
            if let Ok(path_env) = std::env::var("PATH") {
                for dir in std::env::split_paths(&path_env) {
                    let full = dir.join(&cmd);
                    if full.is_file() && super::is_executable(&full) {
                        return Some(Command::External(full));
                    }
                }
            }
            None
        }
    }
}

mod pipeline {
    use super::builtin::{Context, Table};
    use super::command::Command;
    use super::exec::{Spec, open_file};
    use std::io::{self, Write};
    use std::os::unix::process::CommandExt;
    use std::process::{Command as SysCommand, Stdio};

    pub struct Pipeline {
        pub stages: Vec<Spec>,
    }

    impl Pipeline {
        pub fn parse(line: &str) -> Option<Pipeline> {
            let mut stages = Vec::new();
            for part in line.split('|') {
                if let Some(spec) = super::exec::parse_command(part.trim()) {
                    stages.push(spec);
                } else {
                    return None;
                }
            }
            Some(Pipeline { stages })
        }

        pub fn execute(&self, table: &Table) -> i32 {
            let mut previous_stdout: Option<Stdio> = None;
            let mut children = Vec::new();

            for (i, stage) in self.stages.iter().enumerate() {
                let is_last = i == self.stages.len() - 1;

                match Command::find(stage.cmd.clone(), table) {
                    Some(Command::Builtin(name)) => {
                        let mut out_writer: Box<dyn Write> = if is_last {
                            if let Some((path, mode)) = &stage.stdout {
                                Box::new(open_file(path, mode.clone()).unwrap())
                            } else {
                                Box::new(io::stdout())
                            }
                        } else {
                            let (reader, writer) = std::io::pipe().unwrap();
                            previous_stdout = Some(Stdio::from(reader));
                            Box::new(writer)
                        };
                        let mut err_writer: Box<dyn Write> =
                            if let Some((path, mode)) = &stage.stderr {
                                Box::new(open_file(path, mode.clone()).unwrap())
                            } else {
                                Box::new(io::stderr())
                            };

                        let builtin = table.map.get(&name).unwrap();
                        let shell = table.get_shell();
                        builtin.run(Context {
                            args: &stage.args,
                            table,
                            out: &mut *out_writer,
                            err: &mut *err_writer,
                            shell,
                        });
                    }

                    Some(Command::External(path)) => {
                        let mut cmd = SysCommand::new(&path);
                        cmd.arg0(&stage.cmd).args(&stage.args);

                        if let Some(prev) = previous_stdout.take() {
                            cmd.stdin(prev);
                        }
                        if !is_last {
                            let (reader, writer) = std::io::pipe().unwrap();
                            cmd.stdout(writer);
                            previous_stdout = Some(Stdio::from(reader));
                        } else if let Some((path, mode)) = &stage.stdout {
                            cmd.stdout(open_file(path, mode.clone()).unwrap());
                        }
                        if let Some((path, mode)) = &stage.stderr {
                            cmd.stderr(open_file(path, mode.clone()).unwrap());
                        }

                        let child = cmd.spawn().unwrap();
                        children.push(child);
                    }

                    None => {
                        eprintln!("{}: command not found", stage.cmd);
                        return 127;
                    }
                }
            }

            let mut last_code = 0;
            for mut c in children {
                last_code = c.wait().unwrap().code().unwrap_or(128);
            }
            last_code
        }
    }
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::metadata(path) {
        Ok(m) => m.permissions().mode() & 0o111 != 0,
        Err(_) => false,
    }
}
