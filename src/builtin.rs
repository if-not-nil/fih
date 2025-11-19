use rustyline::history::History;

use super::{Shell, command::Command};
use std::collections::HashMap;
use std::env;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};

pub struct Context<'a> {
    pub args: &'a [String],
    pub table: &'a Table,
    pub out: &'a mut dyn Write,
    pub err: &'a mut dyn Write,
    pub shell: Option<Arc<Mutex<Shell>>>,
}

pub trait Builtin: Send + Sync + 'static {
    fn run(&self, ctx: Context) -> i32;
}

#[derive(Clone)]
pub struct Table {
    pub map: Arc<HashMap<String, Arc<dyn Builtin>>>,
    shell: Arc<Mutex<Option<Weak<Mutex<Shell>>>>>,
}

impl Table {
    pub fn new() -> Table {
        let mut map: HashMap<String, Arc<dyn Builtin>> = HashMap::new();

        map.insert("prompt".into(), Arc::new(Prompt));
        map.insert("pwd".into(), Arc::new(Pwd));
        map.insert("cd".into(), Arc::new(Cd));
        map.insert("echo".into(), Arc::new(Echo));
        map.insert("type".into(), Arc::new(Type));
        map.insert("history".into(), Arc::new(HistoryCmd));
        map.insert("exit".into(), Arc::new(Exit));

        Table {
            map: Arc::new(map),
            shell: Arc::new(Mutex::new(None)),
        }
    }

    pub fn set_shell(&mut self, shell: Arc<Mutex<Shell>>) {
        *self.shell.lock().unwrap() = Some(Arc::downgrade(&shell));
    }

    pub fn get_shell(&self) -> Option<Arc<Mutex<Shell>>> {
        self.shell
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|weak| weak.upgrade())
    }
}

struct Prompt;
impl Builtin for Prompt {
    fn run(&self, ctx: Context) -> i32 {
        write!(
            ctx.out,
            "{} $ ",
            env::current_dir()
                .unwrap_or(PathBuf::new())
                .to_str()
                .unwrap_or("cant convert path")
        )
        .ok();
        ctx.out.flush().ok();
        0
    }
}

struct Pwd;
impl Builtin for Pwd {
    fn run(&self, ctx: Context) -> i32 {
        writeln!(ctx.out, "{}", env::current_dir().unwrap().display()).ok();
        0
    }
}

struct Cd;
impl Builtin for Cd {
    fn run(&self, ctx: Context) -> i32 {
        let target = if ctx.args.is_empty() {
            env::home_dir().unwrap()
        } else {
            let a = &ctx.args[0];
            if let Some(rest) = a.strip_prefix("~/") {
                let mut b = env::home_dir().unwrap();
                b.push(rest);
                b
            } else if a == "~" {
                env::home_dir().unwrap()
            } else {
                PathBuf::from(a)
            }
        };

        if !target.is_dir() {
            writeln!(
                ctx.err,
                "cd: {}: No such file or directory",
                target.display()
            )
            .ok();
            return 1;
        }
        if let Err(e) = env::set_current_dir(&target) {
            writeln!(ctx.err, "cd: {}", e).ok();
            return 1;
        }
        0
    }
}

struct Echo;
impl Builtin for Echo {
    fn run(&self, ctx: Context) -> i32 {
        writeln!(ctx.out, "{}", ctx.args.join(" ")).ok();
        0
    }
}

struct Type;
impl Builtin for Type {
    fn run(&self, ctx: Context) -> i32 {
        if ctx.args.is_empty() {
            writeln!(ctx.err, "type: missing argument").ok();
            return 1;
        }
        let name = &ctx.args[0];
        match Command::find(name.clone(), ctx.table) {
            Some(Command::Builtin(_)) => writeln!(ctx.out, "{name} is a shell builtin").ok(),
            Some(Command::External(p)) => writeln!(ctx.out, "{name} is {}", p.display()).ok(),
            None => writeln!(ctx.out, "{name}: not found").ok(),
        };
        0
    }
}

struct HistoryCmd;
impl Builtin for HistoryCmd {
    fn run(&self, ctx: Context) -> i32 {
        let Some(shell_arc) = ctx.shell else {
            writeln!(ctx.err, "history: shell context not available").ok();
            return 0;
        };
        let mut shell = shell_arc.lock().unwrap();
        // write to file
        if ctx.args.get(0) == Some(&"-w".to_string()) {
            let Some(path_str) = ctx.args.get(1) else {
                writeln!(ctx.err, "history: usage is `history -w <filename>`").ok();
                return 1;
            };

            let contents = shell
                .rl
                .history()
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join("\n");

            if let Err(e) = std::fs::write(path_str, format!("{contents}\n")) {
                writeln!(ctx.err, "history: {e}").ok();
                return 1;
            }
            shell.last_appended = contents.lines().count();
            return 0;
        }
        // append to file
        if ctx.args.get(0) == Some(&"-a".to_string()) {
            let Some(path_str) = ctx.args.get(1) else {
                writeln!(ctx.err, "history: usage is `history -a <filename>`").ok();
                return 1;
            };

            let history = shell.rl.history();
            let total = history.len();

            if shell.last_appended < total {
                let new_entries = history
                    .iter()
                    .skip(shell.last_appended)
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");

                let mut opts = OpenOptions::new();
                opts.append(true).write(true).create(true);
                let mut file = match opts.open(path_str) {
                    Ok(w) => w,
                    Err(err) => {
                        writeln!(ctx.err, "history: {}", err).ok();
                        return 1;
                    }
                };

                file.write_all(format!("{new_entries}\n").as_bytes()).ok();
                shell.last_appended = total;
            }

            return 0;
        }
        // read from file
        if ctx.args.get(0) == Some(&"-r".to_string()) {
            let Some(path_str) = ctx.args.get(1) else {
                writeln!(ctx.err, "history: usage is `history -r <filename>`").ok();
                return 1;
            };

            let f = match File::open(&PathBuf::from(path_str)) {
                Ok(file) => file,
                Err(err) => {
                    writeln!(ctx.err, "history: couldn't open file ({})", err).ok();
                    return 1;
                }
            };

            for line_result in std::io::BufReader::new(f).lines() {
                if let Ok(line) = line_result {
                    shell.rl.add_history_entry(&line).ok();
                } else {
                    eprintln!("history: failed to read a line from the file");
                }
            }
            return 0;
        }
        // display history (last 20 entries by default)
        let history = shell.rl.history();
        let total = history.len();
        let n = ctx
            .args
            .get(0)
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(20);

        let start = if total > n { total - n } else { 0 };

        for (i, entry) in history.iter().enumerate().skip(start) {
            writeln!(ctx.out, "{:5}  {}", i + 1, entry).ok();
        }
        0
    }
}

struct Exit;
impl Builtin for Exit {
    fn run(&self, ctx: Context) -> i32 {
        if let Some(shell_arc) = &ctx.shell {
            let mut shell = shell_arc.lock().unwrap_or_else(|_| std::process::exit(0));
            // nothing should be displayed after calling exit
            let _ = shell.append_history_if_needed();
        }

        let code = ctx
            .args
            .get(0)
            .and_then(|v| v.parse::<i32>().ok())
            .unwrap_or(0);

        std::process::exit(code);
    }
}
