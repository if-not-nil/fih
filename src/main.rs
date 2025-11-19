use std::fs::OpenOptions;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
mod parser;

mod builtin;
use crate::builtin::Context;
use crate::complete::ShellHelper;
use rustyline::error::ReadlineError;
use rustyline::history::DefaultHistory;
use rustyline::{CompletionType, Config, Editor};

fn main() -> anyhow::Result<()> {
    let shell = Arc::new(Mutex::new(Shell::new()));

    // pass shell reference to table
    shell.lock().unwrap().table.set_shell(shell.clone());

    if let Ok(histfile) = std::env::var("HISTFILE") {
        let mut sh = shell.lock().unwrap();

        let mut opts = OpenOptions::new();
        opts.read(true).create(true).write(true).append(true);
        let file = opts.open(&histfile)?;

        use std::io::{BufRead, BufReader};

        for line in BufReader::new(file).lines() {
            if let Ok(entry) = line {
                let _ = sh.rl.add_history_entry(entry);
            }
        }

        sh.last_appended = sh.rl.history().iter().count();
    }

    loop {
        let mut sh = shell.lock().unwrap();
        let prompt = {
            let table = sh.table.clone();
            if let Some(prompt_builtin) = table.map.get("prompt") {
                let mut buf = Vec::new();
                {
                    let mut writer = std::io::BufWriter::new(&mut buf);
                    prompt_builtin.run(Context {
                        args: &[],
                        table: &table,
                        out: &mut writer,
                        err: &mut std::io::stderr(),
                        shell: table.get_shell(),
                    });
                }
                String::from_utf8_lossy(&buf).into_owned()
            } else {
                "$ ".to_string()
            }
        };

        let readline = sh.rl.readline(&prompt);
        let line = match readline {
            Ok(line) => line,
            Err(ReadlineError::Interrupted) => {
                continue;
            }
            Err(ReadlineError::Eof) => {
                println!("quitting...");
                let _ = sh.append_history_if_needed();
                break Ok(());
            }
            Err(err) => {
                println!("readline error: {:?}", err);
                let _ = sh.append_history_if_needed();
                break Err(err.into());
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

            let parsed = parser::Parser::parse(cmd);
            if let Err(e) = parsed.eval(&table) {
                eprintln!("fih internal error: {e}")
            };

            // reacquire shell lock for next iteration
            sh = shell.lock().unwrap();
        }
    }
}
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

    fn append_history_if_needed(&mut self) -> anyhow::Result<bool> {
        let histfile = match std::env::var("HISTFILE") {
            Ok(v) if !v.is_empty() => v,
            _ => return Ok(false), // not set
        };

        let history = self.rl.history();
        let total = history.iter().count();

        if self.last_appended >= total {
            return Ok(false); // nothing new
        }

        let new_entries = history
            .iter()
            .skip(self.last_appended)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");

        let file = std::fs::OpenOptions::new()
            .append(true)
            .write(true)
            .create(true)
            .open(&histfile)?;

        let mut writer = BufWriter::new(file);

        // always end with newline like bash
        let _ = writer.write(format!("{new_entries}\n").as_bytes());

        self.last_appended = total;
        Ok(true)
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
                    let Ok(entries) = std::fs::read_dir(dir) else {
                        continue;
                    };
                    for entry in entries.flatten() {
                        let Ok(name) = entry.file_name().into_string() else {
                            continue;
                        };
                        if !(name.starts_with(prefix) && is_executable(&entry.path())) {
                            continue;
                        }
                        candidates.push(rustyline::completion::Pair {
                            display: name.clone(),
                            replacement: format!("{} ", name),
                        });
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
                        let Ok(name) = entry.file_name().into_string() else {
                            continue;
                        };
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
    use anyhow::anyhow;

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
        pub fn execute(&self, table: &Table) -> anyhow::Result<i32> {
            let mut previous_stdout: Option<Stdio> = None;
            let mut children = Vec::new();

            for (i, stage) in self.stages.iter().enumerate() {
                let is_last = i == self.stages.len() - 1;

                match Command::find(stage.cmd.clone(), table) {
                    Some(Command::Builtin(name)) => {
                        let mut out_writer: Box<dyn Write> = if is_last {
                            if let Some((path, mode)) = &stage.stdout {
                                Box::new(open_file(path, mode.clone())?)
                            } else {
                                Box::new(io::stdout())
                            }
                        } else {
                            let (reader, writer) = std::io::pipe()?;
                            previous_stdout = Some(Stdio::from(reader));
                            Box::new(writer)
                        };
                        let mut err_writer: Box<dyn Write> =
                            if let Some((path, mode)) = &stage.stderr {
                                Box::new(open_file(path, mode.clone())?)
                            } else {
                                Box::new(io::stderr())
                            };

                        let builtin = table
                            .map
                            .get(&name)
                            .ok_or_else(|| anyhow!("tried to get '{}' but couldnt", name))?;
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
                            let (reader, writer) = std::io::pipe()?;
                            cmd.stdout(writer);
                            previous_stdout = Some(Stdio::from(reader));
                        } else if let Some((path, mode)) = &stage.stdout {
                            cmd.stdout(open_file(path, mode.clone())?);
                        }
                        if let Some((path, mode)) = &stage.stderr {
                            cmd.stderr(open_file(path, mode.clone())?);
                        }

                        let child = cmd.spawn()?;
                        children.push(child);
                    }

                    None => {
                        eprintln!("{}: command not found", stage.cmd);
                        return Ok(127);
                    }
                }
            }

            let mut last_code = 0;
            for mut c in children {
                last_code = c.wait()?.code().unwrap_or(128);
            }
            Ok(last_code)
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
