use std::{collections::HashSet, env, time::Duration};

use burmalda_client::Api;
use burmalda_contracts::{
    ApprovalDecision, ApprovalStatus, Channel, Run, RunStatus, Session, ToolAccess,
};
use clap::{Parser, Subcommand};
use uuid::Uuid;

#[derive(Parser)]
#[command(name = "adlamrub", about = "adlamrub · shared assistant CLI")]
struct Args {
    #[arg(long, env = "BURMALDA_URL", default_value = "http://127.0.0.1:8080")]
    server: String,
    #[arg(long, env = "BURMALDA_ALLOW_PRIVATE_HTTP")]
    allow_private_http: bool,
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List shared sessions and their IDs.
    Sessions,
    /// Create a session, optionally reusing a key from an interrupted submission.
    New {
        title: String,
        #[arg(long)]
        key: Option<String>,
    },
    /// Reopen a session and show its run history.
    History { session: Uuid },
    /// Submit a turn and print its run ID.
    Send {
        session: Uuid,
        input: String,
        #[arg(long)]
        key: Option<String>,
        /// Enable a comma-separated list of tool scopes for this run.
        #[arg(long)]
        tool_access: Option<ToolAccess>,
    },
    /// Read the current state of a run.
    Status { run: Uuid },
    /// Poll an existing run to completion. Ctrl+C leaves the run on the server.
    Watch { run: Uuid },
    /// Request cancellation of a run.
    Cancel { run: Uuid },
    /// Show exact pending and recorded actions for a run.
    Approvals { run: Uuid },
    /// Approve one reviewed action by its ID.
    Approve {
        run: Uuid,
        approval: Uuid,
        /// Confirm that you reviewed a destructive shell command.
        #[arg(long)]
        confirm_destructive: bool,
    },
    /// Deny one reviewed action by its ID.
    Deny { run: Uuid, approval: Uuid },
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    match execute(Args::parse()).await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("adlamrub · {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

async fn execute(args: Args) -> Result<(), Box<dyn std::error::Error>> {
    let token = env::var("BURMALDA_API_TOKEN").map_err(|_| "Set BURMALDA_API_TOKEN.")?;
    let api = Api::connect(&args.server, &token, args.allow_private_http)?;
    let json = args.json;

    match args.command {
        Command::Sessions => {
            let sessions = api.sessions().await?;
            if json {
                println!("{}", serde_json::to_string(&sessions)?);
            } else {
                println!("adlamrub · sessions");
                for session in sessions {
                    show_session(&session);
                }
            }
        }
        Command::New { title, key } => {
            let session = api.create_session(title, &submission_key(key)).await?;
            if json {
                println!("{}", serde_json::to_string(&session)?);
            } else {
                show_session(&session);
            }
        }
        Command::History { session } => {
            let runs = api.history(session).await?;
            if json {
                println!("{}", serde_json::to_string(&runs)?);
            } else {
                for run in runs {
                    println!(
                        "\nYou ({}): {}",
                        run.channel.as_str(),
                        terminal_text(&run.input)
                    );
                    show_run(&run, false)?;
                }
            }
        }
        Command::Send {
            session,
            input,
            key,
            tool_access,
        } => {
            let run = api
                .submit_with_access(
                    session,
                    input,
                    Channel::Cli,
                    &submission_key(key),
                    tool_access.unwrap_or_else(ToolAccess::ask),
                )
                .await?;
            show_run(&run, json)?;
        }
        Command::Status { run } => show_run(&api.run(run).await?, json)?,
        Command::Cancel { run } => show_run(&api.cancel(run).await?, json)?,
        Command::Watch { run } => watch(&api, run, json).await?,
        Command::Approvals { run } => {
            println!("{}", review_json(&api.approvals(run).await?, json)?);
        }
        Command::Approve {
            run,
            approval,
            confirm_destructive,
        } => {
            let result = api
                .review_approval(
                    run,
                    approval,
                    burmalda_contracts::DecideApproval {
                        decision: ApprovalDecision::Approve,
                        confirm_destructive,
                    },
                    None,
                )
                .await?;
            println!("{}", review_json(&result, json)?);
        }
        Command::Deny { run, approval } => {
            let result = api
                .decide_approval(run, approval, ApprovalDecision::Deny)
                .await?;
            println!("{}", review_json(&result, json)?);
        }
    }
    Ok(())
}

fn review_json(value: &impl serde::Serialize, machine: bool) -> Result<String, serde_json::Error> {
    if machine {
        return serde_json::to_string(value);
    }
    let rendered = serde_json::to_string_pretty(value)?;
    let mut escaped = String::with_capacity(rendered.len());
    for character in rendered.chars() {
        if matches!(character, '\u{007f}'..='\u{009f}' | '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        {
            use std::fmt::Write;
            write!(escaped, "\\u{:04x}", u32::from(character)).expect("write to String");
        } else {
            escaped.push(character);
        }
    }
    Ok(terminal_text(&escaped))
}

fn submission_key(key: Option<String>) -> String {
    let key = key.unwrap_or_else(|| Uuid::new_v4().to_string());
    eprintln!("adlamrub · idempotency key: {}", terminal_text(&key));
    key
}

fn show_session(session: &Session) {
    println!("{}\t{}", session.id, terminal_text(&session.title));
}

fn show_run(run: &Run, json: bool) -> Result<(), serde_json::Error> {
    if json {
        println!("{}", serde_json::to_string(run)?);
    } else {
        println!("{}\t{}", run.id, run.status.as_str());
        if let Some(output) = &run.output {
            println!("{}", terminal_text(output));
        }
        if let Some(error) = &run.error {
            println!(
                "{}: {}",
                terminal_text(&error.code),
                terminal_text(&error.message)
            );
        }
    }
    Ok(())
}

fn terminal_text(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character.is_control() && !matches!(character, '\n' | '\t') {
                '\u{fffd}'
            } else {
                character
            }
        })
        .collect()
}

async fn watch(api: &Api, id: Uuid, json: bool) -> Result<(), Box<dyn std::error::Error>> {
    let mut previous = None;
    let mut delay = 1;
    let mut shown = HashSet::new();
    loop {
        match api.run(id).await {
            Ok(run) => {
                delay = 1;
                if run.status.is_terminal() {
                    return Ok(show_run(&run, json)?);
                }
                if !json && previous != Some(run.status) {
                    show_run(&run, false)?;
                }
                if !json
                    && run.status == RunStatus::Running
                    && let Ok(approvals) = api.approvals(id).await
                {
                    for approval in approvals.into_iter().filter(|value| {
                        value.status == ApprovalStatus::Pending && shown.insert(value.id)
                    }) {
                        println!("{}", review_json(&approval, false)?);
                        println!(
                            "Use adlamrub approve {id} {} or adlamrub deny {id} {}.",
                            approval.id, approval.id
                        );
                    }
                }
                previous = Some(run.status);
            }
            Err(error) if error.retryable => {
                eprintln!("adlamrub · {error} Retrying in {delay}s.");
                delay = (delay * 2).min(10);
            }
            Err(error) => return Err(error.into()),
        }
        tokio::select! {
            _ = tokio::signal::ctrl_c() => return Ok(()),
            _ = tokio::time::sleep(Duration::from_secs(delay)) => {}
        }
    }
}
