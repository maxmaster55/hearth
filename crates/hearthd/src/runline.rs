//! Turns one pasted `docker run` line into a compose file, for the custom
//! install. Only a small, known set of flags is accepted; anything else is
//! refused by name rather than dropped, so the file the admin confirms runs
//! what the line said. No crate in the workspace does this, and a general
//! Docker CLI parser would accept the flags this refuses.

use serde_yaml_ng::{Mapping, Value};

/// What a `docker run` line asks for.
#[derive(Debug, Default, PartialEq)]
pub struct Run {
    pub name: Option<String>,
    pub image: String,
    pub ports: Vec<String>,
    pub volumes: Vec<String>,
    pub env: Vec<String>,
    pub restart: Option<String>,
    /// Arguments after the image: the container's command.
    pub command: Vec<String>,
}

/// Whether the pasted text is a `docker run` line rather than a file.
pub fn looks_like_run(text: &str) -> bool {
    let mut words = text.split_whitespace();
    let first = match words.next() {
        Some("sudo") => words.next(),
        other => other,
    };
    first == Some("docker")
}

/// Reads one `docker run` line.
pub fn parse(line: &str) -> Result<Run, String> {
    let words = tokenize(line)?;
    let mut words = words.iter().map(String::as_str).peekable();
    if words.peek() == Some(&"sudo") {
        words.next();
    }
    if words.next() != Some("docker") {
        return Err("Paste a line that starts with `docker run`.".into());
    }
    match words.next() {
        Some("run") => {}
        Some("container") if words.next() == Some("run") => {}
        _ => return Err("Only `docker run` can be turned into an app.".into()),
    }
    let mut run = Run::default();
    while let Some(word) = words.next() {
        if !word.starts_with('-') || word == "-" {
            run.image = word.to_owned();
            run.command = words.map(str::to_owned).collect();
            break;
        }
        // `--flag=value`, `--flag value`, `-x value` or `-xvalue`.
        let (flag, attached) = match word.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") || flag.len() == 2 => {
                (flag, Some(value.to_owned()))
            }
            _ if !word.starts_with("--")
                && word.len() > 2
                && matches!(word.as_bytes()[1], b'p' | b'v' | b'e') =>
            {
                (&word[..2], Some(word[2..].to_owned()))
            }
            _ => (word, None),
        };
        let mut value = |what: &str| {
            attached
                .clone()
                .or_else(|| words.next().map(str::to_owned))
                .ok_or_else(|| format!("{flag} needs {what}."))
        };
        match flag {
            "--name" => run.name = Some(value("a name")?),
            "-p" | "--publish" => run.ports.push(value("a port, like 8080:80")?),
            "-v" | "--volume" => run.volumes.push(value("a folder, like /DATA/x:/config")?),
            "-e" | "--env" => {
                let env = value("a variable, like TZ=UTC")?;
                // A bare name would take its value from Hearth's own
                // environment when compose runs, not from the admin's shell.
                if !env.contains('=') {
                    return Err(format!(
                        "-e {env} takes its value from the shell. Write -e {env}=value instead."
                    ));
                }
                run.env.push(env);
            }
            "--restart" => run.restart = Some(value("a policy, like unless-stopped")?),
            "--privileged" => {
                return Err("--privileged gives the container the whole machine, so Hearth does not install it. Remove the flag, or install a compose file you have checked.".into())
            }
            "--network" | "--net" => {
                let network = value("a network")?;
                if network == "host" {
                    return Err("--network host shares the server's network with the container, so Hearth does not install it from a run line. Use published ports instead, or install a compose file you have checked.".into());
                }
                return Err(format!(
                    "--network {network} is not something a run line can set here. Install a compose file instead."
                ));
            }
            // Ways of running a container that a stack does anyway.
            "-d" | "--detach" | "-i" | "--interactive" | "-t" | "--tty" | "--rm" => {}
            short if is_short_switches(short) => {}
            other => {
                return Err(format!(
                    "{other} is not supported in a run line. Hearth accepts --name, -p, -v, -e and --restart; for anything else, install a compose file."
                ))
            }
        }
    }
    if run.image.is_empty() {
        return Err("The line names no image.".into());
    }
    Ok(run)
}

/// `-dit` and the like: only the switches that change nothing for a stack.
fn is_short_switches(word: &str) -> bool {
    word.len() > 2 && !word.starts_with("--") && word[1..].chars().all(|c| "dit".contains(c))
}

impl Run {
    /// The compose file for this run, as project `id`.
    pub fn compose(&self, id: &str) -> String {
        // Compose expands `$` in every value; the line meant it literally.
        let literal = |text: &str| Value::String(text.replace('$', "$$"));
        let strings = |list: &[String]| Value::Sequence(list.iter().map(|t| literal(t)).collect());
        let mut service = Mapping::new();
        service.insert("image".into(), literal(&self.image));
        // `no` is compose's default, and unquoted it reads as false.
        if let Some(restart) = self.restart.as_ref().filter(|r| *r != "no") {
            service.insert("restart".into(), literal(restart));
        }
        if !self.ports.is_empty() {
            service.insert("ports".into(), strings(&self.ports));
        }
        if !self.volumes.is_empty() {
            service.insert("volumes".into(), strings(&self.volumes));
        }
        if !self.env.is_empty() {
            service.insert("environment".into(), strings(&self.env));
        }
        if !self.command.is_empty() {
            service.insert("command".into(), strings(&self.command));
        }
        let mut services = Mapping::new();
        services.insert(id.into(), Value::Mapping(service));
        let mut file = Mapping::new();
        file.insert("name".into(), id.into());
        file.insert("services".into(), Value::Mapping(services));
        // A named volume must be declared, or compose refuses the file.
        let mut named = Mapping::new();
        for volume in &self.volumes {
            let source = volume.split(':').next().unwrap_or_default();
            let is_path = source.starts_with(['/', '.', '~']);
            if !is_path && volume.contains(':') && !named.contains_key(source) {
                named.insert(literal(source), Value::Mapping(Mapping::new()));
            }
        }
        if !named.is_empty() {
            file.insert("volumes".into(), Value::Mapping(named));
        }
        serde_yaml_ng::to_string(&Value::Mapping(file)).unwrap_or_default()
    }

    /// A name for the app: `--name`, else the image's own name.
    pub fn suggested_name(&self) -> String {
        if let Some(name) = &self.name {
            return name.clone();
        }
        let image = self.image.split('@').next().unwrap_or_default();
        let last = image.rsplit('/').next().unwrap_or(image);
        last.split(':').next().unwrap_or(last).to_owned()
    }
}

/// Splits a line the way a POSIX shell would for plain words, single and
/// double quotes, backslash escapes and `\` line continuations. Anything
/// that would make the shell do more (pipes, `;`, `$(...)`, redirection,
/// variables) is refused rather than guessed at.
fn tokenize(line: &str) -> Result<Vec<String>, String> {
    let refuse = |what: &str| {
        Err(format!(
            "The line uses {what}, which only a shell understands. Paste the plain `docker run` command."
        ))
    };
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => word.push(c),
                        None => return Err("A single quote is not closed.".into()),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(c @ ('"' | '\\' | '$' | '`')) => word.push(c),
                            Some('\n') => {}
                            Some(c) => {
                                word.push('\\');
                                word.push(c);
                            }
                            None => return Err("A double quote is not closed.".into()),
                        },
                        Some('$' | '`') => return refuse("a variable or a command inside quotes"),
                        Some(c) => word.push(c),
                        None => return Err("A double quote is not closed.".into()),
                    }
                }
            }
            '\\' => match chars.next() {
                // A continuation, also with Windows line ends.
                Some('\n') => {}
                Some('\r') if chars.peek() == Some(&'\n') => {
                    chars.next();
                }
                Some(c) => {
                    in_word = true;
                    word.push(c);
                }
                None => {}
            },
            // A second line would run as this container's command.
            '\n' | '\r' if chars.clone().any(|n| !n.is_whitespace()) => {
                return Err(
                    "Paste one docker run command; end a line with \\ to continue it.".into(),
                )
            }
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            '|' | ';' | '&' | '<' | '>' => return refuse(&format!("`{c}`")),
            '$' | '`' => return refuse("a variable or a command"),
            '#' if !in_word => break,
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_official_shaped_line_becomes_a_service() {
        let line = "docker run -d --name=jellyfin -p 8096:8096 -v /DATA/AppData/jellyfin/config:/config \\\n  -e TZ=Europe/Berlin --env 'PUID=1000' --restart unless-stopped jellyfin/jellyfin:10.9";
        let run = parse(line).unwrap();
        assert_eq!(
            run,
            Run {
                name: Some("jellyfin".into()),
                image: "jellyfin/jellyfin:10.9".into(),
                ports: vec!["8096:8096".into()],
                volumes: vec!["/DATA/AppData/jellyfin/config:/config".into()],
                env: vec!["TZ=Europe/Berlin".into(), "PUID=1000".into()],
                restart: Some("unless-stopped".into()),
                command: Vec::new(),
            }
        );
        let text = run.compose("jellyfin");
        let doc: Value = serde_yaml_ng::from_str(&text).unwrap();
        let service = &doc["services"]["jellyfin"];
        assert_eq!(doc["name"], "jellyfin");
        assert_eq!(service["image"], "jellyfin/jellyfin:10.9");
        assert_eq!(service["ports"][0], "8096:8096");
        assert_eq!(service["environment"][1], "PUID=1000");
        assert_eq!(service["restart"], "unless-stopped");
    }

    #[test]
    fn short_forms_quotes_and_a_command_are_read() {
        let run = parse(r#"sudo docker container run -dit -p8080:80 -v"/srv/my files:/data" --rm alpine sh -c "echo 'hi there'""#).unwrap();
        assert_eq!(run.ports, vec!["8080:80"]);
        assert_eq!(run.volumes, vec!["/srv/my files:/data"]);
        assert_eq!(run.command, vec!["sh", "-c", "echo 'hi there'"]);
        assert_eq!(run.suggested_name(), "alpine");
        assert_eq!(
            parse("docker run ghcr.io/home/app:1@sha256:ab")
                .unwrap()
                .suggested_name(),
            "app"
        );
    }

    #[test]
    fn dangerous_or_unknown_lines_are_refused_with_the_reason() {
        let cases = [
            ("docker run --privileged nginx", "--privileged"),
            ("docker run --network host nginx", "host"),
            ("docker run --net=host nginx", "host"),
            ("docker run --cap-add NET_ADMIN nginx", "--cap-add"),
            ("docker run -d nginx; rm -rf /", "`;`"),
            ("docker run -e A=$HOME nginx", "variable"),
            ("docker run -e 'A=b nginx", "not closed"),
            ("docker run -d", "no image"),
            ("docker run -e SECRET nginx", "SECRET=value"),
            ("docker run nginx\ndocker logs x", "one docker run"),
            ("docker ps", "docker run"),
            ("podman run nginx", "docker run"),
        ];
        for (line, needle) in cases {
            let err = parse(line).unwrap_err();
            assert!(err.contains(needle), "{line}: {err}");
        }
    }

    #[test]
    fn the_file_keeps_dollars_and_declares_named_volumes() {
        let run = parse("docker run -e 'P=a$$b' -v data:/data -v /srv/x:/x --restart no alpine sh -c 'echo $PATH'\n").unwrap();
        let doc: Value = serde_yaml_ng::from_str(&run.compose("app")).unwrap();
        let service = &doc["services"]["app"];
        assert_eq!(service["environment"][0], "P=a$$$$b");
        assert_eq!(service["command"][2], "echo $$PATH");
        assert!(service.get("restart").is_none());
        let volumes = doc["volumes"].as_mapping().unwrap();
        assert_eq!(volumes.len(), 1);
        assert!(volumes.contains_key("data"));
    }

    #[test]
    fn a_run_line_is_told_from_a_file() {
        assert!(looks_like_run("  docker run nginx"));
        assert!(looks_like_run("sudo docker run nginx"));
        assert!(!looks_like_run("services:\n  web:\n    image: nginx\n"));
    }
}
