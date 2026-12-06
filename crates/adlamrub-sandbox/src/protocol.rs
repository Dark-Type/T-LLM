use adlamrub_contracts::{ClientFile, Problem};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(crate) const WORKSPACE: &str = "/workspace";
pub(crate) const MAX_REQUEST_BYTES: usize = 32 * 1024;
pub(crate) const MAX_FILE_BYTES: usize = 8 * 1024;
pub(crate) const MAX_TOOL_OUTPUT: usize = 12 * 1024;

#[derive(Debug, Serialize, Deserialize)]
#[serde(
    tag = "name",
    content = "arguments",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(crate) enum Operation {
    Tree {
        #[serde(default = "root")]
        path: String,
        #[serde(default = "default_depth")]
        depth: u8,
    },
    ReadText {
        path: String,
    },
    WriteText {
        path: String,
        text: String,
        expected_sha256: Option<String>,
    },
    Instructions {
        path: String,
    },
    SkillsList {},
    SkillActivate {
        name: String,
    },
    RunShell {
        command: String,
        #[serde(default = "root")]
        cwd: String,
        timeout_seconds: Option<u64>,
    },
    CompileSavedRust(ClientFile),
    PreviewWrite {
        path: String,
        text: String,
        expected_sha256: Option<String>,
    },
    PreviewShell {
        command: String,
        cwd: String,
    },
}

impl Operation {
    pub(crate) fn requires_approval(&self) -> bool {
        matches!(
            self,
            Self::WriteText { .. } | Self::RunShell { .. } | Self::CompileSavedRust(_)
        )
    }

    pub(crate) fn output_limit(&self) -> usize {
        match self {
            Self::PreviewWrite { .. } => MAX_FILE_BYTES * 6 + 1024,
            _ => MAX_TOOL_OUTPUT,
        }
    }
}

fn root() -> String {
    ".".into()
}

fn default_depth() -> u8 {
    2
}

pub(crate) fn problem(code: &str, message: &str) -> Problem {
    Problem {
        code: code.into(),
        message: message.into(),
    }
}

pub(crate) fn tools(compiler: bool) -> Vec<Value> {
    let path = || json!({"type":"string","minLength":1,"maxLength":512});
    let spec = |name, description, required, properties| {
        json!({"name":name,"description":description,"inputSchema":{
            "type":"object","properties":properties,"required":required,"additionalProperties":false,
        }})
    };
    let mut tools: Vec<_> = adlamrub_contracts::workspace_read_tools()
        .into_iter()
        .map(|tool| json!(tool))
        .collect();
    tools.insert(2, spec(
        "write_text",
        "Atomically replace a workspace file. Resolve instructions for this path first. Pass the SHA-256 from read_text, or null to create a new file.",
        &["path", "text", "expected_sha256"] as &[&str],
        json!({"path":path(),"text":{"type":"string","maxLength":8192},
         "expected_sha256":{"type":["string","null"],"pattern":"^[a-f0-9]{64}$"}}),
    ));
    tools.push(spec(
        "run_shell",
        "Run Bash in an isolated Linux container. Resolve instructions for the working directory first.",
        &["command"],
        json!({"command":{"type":"string","minLength":1,"maxLength":4096},
         "cwd":path(),"timeout_seconds":{"type":"integer","minimum":1,"maximum":20}}),
    ));
    if compiler {
        tools.push(spec(
            "compile_saved_rust",
            "Compile the exact saved Rust source in a disposable Linux container.",
            &["folder", "name", "text"],
            json!({"folder":{"type":"string"},"name":{"type":"string"},"text":{"type":"string"}}),
        ));
    }
    tools
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runner_catalog_matches_the_clients_allowlist() {
        let declared = tools(false);
        let names: Vec<_> = declared
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, adlamrub_contracts::WORKSPACE_TOOLS);
        assert_eq!(tools(true).last().unwrap()["name"], "compile_saved_rust");
    }
}
