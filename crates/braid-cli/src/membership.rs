use anyhow::{ensure, Context, Result};
use braid_core::admin;
use clap::{Args, Subcommand};
use serde_json::{json, Value};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

#[derive(Args)]
pub struct Membership {
    #[arg(long, global = true)]
    admin_sock: Option<PathBuf>,
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    action: Action,
}

#[derive(Args)]
struct Revision {
    /// Current local revision from membership status.
    #[arg(long)]
    revision: u64,
}

#[derive(Args)]
struct Confirmed {
    #[command(flatten)]
    current: Revision,
    /// Confirm this change.
    #[arg(long, required = true)]
    confirm: bool,
}

#[derive(Args)]
struct Input {
    /// Read a ticket or manifest from this file (default: standard input).
    #[arg(long)]
    input: Option<PathBuf>,
}

#[derive(Subcommand)]
enum Action {
    /// Show local membership and devices that have not confirmed this revision.
    Status,
    /// Create a managed network as owner.
    Create(Confirmed),
    /// Write a manifest to a new private file.
    Export {
        #[command(flatten)]
        current: Revision,
        #[arg(long)]
        output: PathBuf,
    },
    /// Preview a manifest without applying it.
    Inspect {
        #[command(flatten)]
        current: Revision,
        #[command(flatten)]
        source: Input,
    },
    /// Apply a manifest after independently verifying the owner's public key.
    Import {
        #[command(flatten)]
        change: Confirmed,
        #[command(flatten)]
        source: Input,
        #[arg(long)]
        owner_key: String,
    },
    /// Add a member using the new device's ticket.
    Add {
        #[command(flatten)]
        current: Revision,
        #[command(flatten)]
        source: Input,
    },
    /// Grant or remove administrator privileges.
    Role {
        name: String,
        #[arg(value_parser = ["admin", "member"])]
        role: String,
        #[command(flatten)]
        current: Revision,
    },
    /// Revoke a named device across the managed network.
    Revoke {
        name: String,
        #[command(flatten)]
        change: Confirmed,
    },
    /// Owner only. Close managed mode across the network, retaining current members.
    Personal(Confirmed),
}

impl Input {
    fn read(&self) -> Result<String> {
        match &self.input {
            Some(path) => read_input(File::open(path).context("open membership input")?),
            None => read_input(io::stdin().lock()),
        }
    }
}

fn read_input(reader: impl Read) -> Result<String> {
    let limit = braid_proto::rpc::MAX_NDJSON_LINE_LEN;
    let mut text = String::new();
    reader.take(limit as u64 + 1).read_to_string(&mut text)?;
    ensure!(text.len() <= limit, "membership input too large");
    let text = text.trim();
    ensure!(!text.is_empty(), "empty membership input");
    Ok(text.to_owned())
}

impl Action {
    fn params(&self) -> Result<Value> {
        Ok(match self {
            Self::Status => json!({"action":"status"}),
            Self::Create(change) => json!({"action":"create","revision":change.current.revision}),
            Self::Export { current, .. } => json!({"action":"export","revision":current.revision}),
            Self::Inspect { current, source } => {
                json!({"action":"inspect","revision":current.revision,"code":source.read()?})
            }
            Self::Import {
                change,
                source,
                owner_key,
            } => {
                json!({"action":"import","revision":change.current.revision,"code":source.read()?,"owner_key":owner_key})
            }
            Self::Add { current, source } => {
                json!({"action":"add","revision":current.revision,"ticket":source.read()?})
            }
            Self::Role {
                name,
                role,
                current,
            } => json!({"action":"role","revision":current.revision,"name":name,"role":role}),
            Self::Revoke { name, change } => {
                json!({"action":"revoke","revision":change.current.revision,"name":name})
            }
            Self::Personal(change) => {
                json!({"action":"personal","revision":change.current.revision})
            }
        })
    }
}

fn save_manifest(path: &Path, code: &str) -> Result<()> {
    ensure!(!code.trim().is_empty(), "empty membership manifest");
    let mut file = tempfile::NamedTempFile::new_in(path.parent().context("invalid output path")?)?;
    writeln!(file, "{code}")?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path)
        .context("save manifest to a new file")?;
    Ok(())
}

impl Membership {
    pub async fn run(self) -> Result<()> {
        let path = self.admin_sock.unwrap_or_else(admin::default_socket_path);
        let result: Value = admin::call(&path, "membership", self.action.params()?).await?;
        let output = match &self.action {
            Action::Export { output, .. } => Some(output.as_path()),
            _ => None,
        };
        let status = public_status(result, output)?;
        if self.json {
            println!("{}", serde_json::to_string_pretty(&status)?);
        } else {
            if matches!(self.action, Action::Inspect { .. }) {
                println!("Manifest preview (no changes applied)");
            }
            print_status(&status);
            if let Some(path) = output {
                println!("Manifest saved to {}", path.display());
            }
        }
        Ok(())
    }
}

fn public_status(mut result: Value, output: Option<&Path>) -> Result<Value> {
    let fields = result
        .as_object_mut()
        .context("invalid membership response")?;
    let code = fields.remove("code");
    if let Some(path) = output {
        let code = code
            .as_ref()
            .and_then(Value::as_str)
            .context("missing membership manifest")?;
        save_manifest(path, code)?;
    }
    Ok(result)
}

fn print_status(status: &Value) {
    let field = |key: &str| status[key].as_str().unwrap_or("-");
    println!(
        "Mode: {}    Role: {}    Revision: {}    Pending: {}",
        field("mode"),
        field("role"),
        status["revision"],
        status["pending"]
    );
    println!(
        "Network: {}\nOwner public key: {}",
        field("network_id"),
        field("owner_key")
    );
    if status["submitted"] == true {
        println!(
            "Request submitted. Verify the published revision and member list before proceeding."
        );
    }
    if let Some(members) = status["members"].as_array() {
        println!("Members ({})", members.len());
        for member in members {
            println!(
                "  {}  {}  {}  {}{}",
                member["name"].as_str().unwrap_or("-"),
                member["ip"].as_str().unwrap_or("-"),
                member["role"].as_str().unwrap_or("-"),
                member["public_key"].as_str().unwrap_or("-"),
                match member["confirmed"].as_bool() {
                    Some(true) => "  confirmed",
                    Some(false) => "  pending",
                    None => "",
                }
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn parse(args: &[&str]) -> Result<Membership, clap::Error> {
        let cli = crate::Cli::try_parse_from(
            ["braid", "membership"]
                .into_iter()
                .chain(args.iter().copied()),
        )?;
        let crate::Command::Membership(command) = cli.command else {
            unreachable!()
        };
        Ok(command)
    }

    #[test]
    fn changes_require_confirmation_and_local_revision() {
        for command in [
            "create",
            "personal",
            "revoke laptop",
            "import --owner-key key",
        ] {
            let mut args: Vec<_> = command.split_whitespace().collect();
            args.push("--confirm");
            assert!(parse(&args).is_err());
            args.pop();
            args.extend(["--revision", "0"]);
            assert!(parse(&args).is_err());
            args.push("--confirm");
            assert!(parse(&args).is_ok());
        }
        assert!(parse(&["role", "x", "owner", "--revision", "1"]).is_err());
        assert!(parse(&["add", "ticket", "--revision", "0"]).is_err());
        assert!(parse(&["export", "--revision", "0"]).is_err());
        assert!(parse(&["inspect"]).is_err());
    }

    #[test]
    fn admin_parameters() {
        let status = parse(&["status", "--json", "--admin-sock", "test.sock"]).unwrap();
        assert!(status.json);
        assert_eq!(status.admin_sock.unwrap(), Path::new("test.sock"));
        assert_eq!(status.action.params().unwrap(), json!({"action":"status"}));
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input");
        std::fs::write(&input, " value\r\n").unwrap();
        for (command, mut expected) in [
            ("create --confirm", json!({})),
            ("export --output file", json!({})),
            ("inspect", json!({"code":"value"})),
            (
                "import --owner-key key --confirm",
                json!({"code":"value","owner_key":"key"}),
            ),
            ("add", json!({"ticket":"value"})),
            ("role x admin", json!({"name":"x","role":"admin"})),
            ("revoke x --confirm", json!({"name":"x"})),
            ("personal --confirm", json!({})),
        ] {
            let mut args: Vec<_> = command.split_whitespace().collect();
            if matches!(args[0], "add" | "inspect" | "import") {
                args.extend(["--input", input.to_str().unwrap()]);
            }
            args.extend(["--revision", "7"]);
            expected["action"] = json!(args[0]);
            expected["revision"] = json!(7);
            assert_eq!(parse(&args).unwrap().action.params().unwrap(), expected);
        }
        assert!(read_input(&b" \n"[..]).is_err());
        assert!(read_input(io::repeat(b'x')).is_err());
    }

    #[test]
    fn export_is_private_and_never_overwrites_or_prints_code() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("manifest");
        let response = json!({"revision":2,"code":"secret"});
        for target in [None, Some(output.as_path())] {
            assert_eq!(
                public_status(response.clone(), target).unwrap(),
                json!({"revision":2})
            );
        }
        assert!(save_manifest(&output, "replacement").is_err());
        assert_eq!(std::fs::read_to_string(&output).unwrap(), "secret\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                output.metadata().unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
}
