use crate::{
    builtin, exec::{RedirectMode, Spec}, pipeline::Pipeline
};

pub struct Parser {
    result: Pipeline,
}

impl Parser {
    pub fn eval(self, table: &builtin::Table) -> anyhow::Result<i32> {
        self.result.execute(table)
    }
    pub fn parse(line: &str) -> Self {
        Self {
            result: match Parser::parse_pipeline(line) {
                Some(r) => r,
                None => Pipeline { stages: vec![] },
            },
        }
    }
    pub fn parse_pipeline(line: &str) -> Option<Pipeline> {
        let mut stages = Vec::new();
        for part in line.split('|') {
            if let Some(spec) = Parser::parse_cmd(part.trim()) {
                stages.push(spec);
            } else {
                return None;
            }
        }
        Some(Pipeline { stages })
    }
    pub fn parse_cmd(line: &str) -> Option<Spec> {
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
