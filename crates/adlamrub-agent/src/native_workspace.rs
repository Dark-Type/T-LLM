use std::{
    future::pending,
    io,
    path::{Path, PathBuf},
};

use adlamrub_contracts::{ApprovalAction, Problem, ToolAccess, ToolScope, destructive_command};
use async_trait::async_trait;
use serde_json::Value;

use crate::{
    agent::{Invocation, PreparedAction, ToolProvider, ToolRequest, ToolSet, ToolSpec, problem},
    sandbox::{self, ShellPlatform, ShellSandbox},
    workspace::{self, Workspace},
};

#[derive(Clone, Default)]
struct ConfiguredTools {
    workspace: Option<(Workspace, PathBuf)>,
    linux: Option<ShellSandbox>,
    windows: Option<ShellSandbox>,
}

pub struct NativeTools {
    inner: Box<dyn ToolProvider>,
    configured: ConfiguredTools,
}

struct NativeRun {
    inner: Box<dyn ToolSet>,
    configured: ConfiguredTools,
    workspace_specs: Vec<ToolSpec>,
    specs: Vec<ToolSpec>,
}

impl NativeTools {
    pub async fn new(
        inner: Box<dyn ToolProvider>,
        root: Option<&Path>,
        linux_image: Option<&str>,
        windows_image: Option<&str>,
        windows_endpoint: Option<&str>,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let workspace = root
            .map(|path| {
                let root = path.canonicalize()?;
                if root.parent().is_none() {
                    return Err(io::Error::other(
                        "Configure a dedicated workspace directory, not the filesystem root.",
                    ));
                }
                Ok((Workspace::open(&root)?, root))
            })
            .transpose()?;
        let linux = match linux_image {
            Some(image) => Some(ShellSandbox::new(image, ShellPlatform::Linux, None).await?),
            None => None,
        };
        let windows = match windows_image {
            Some(image) => {
                Some(ShellSandbox::new(image, ShellPlatform::Windows, windows_endpoint).await?)
            }
            None => None,
        };
        Ok(Self {
            inner,
            configured: ConfiguredTools {
                workspace,
                linux,
                windows,
            },
        })
    }
}

#[async_trait]
impl ToolProvider for NativeTools {
    async fn open(&self, invocation: Invocation) -> Result<Box<dyn ToolSet>, Problem> {
        self.open_scoped(invocation, ToolAccess::default()).await
    }

    async fn open_scoped(
        &self,
        invocation: Invocation,
        access: ToolAccess,
    ) -> Result<Box<dyn ToolSet>, Problem> {
        let reads = access.allows(ToolScope::WorkspaceRead);
        let writes = access.allows(ToolScope::WorkspaceWrite);
        let shell = access.allows(ToolScope::WorkspaceShell);
        let inner_access = if self.configured.workspace.is_some() {
            access
                .without(ToolScope::WorkspaceRead)
                .without(ToolScope::WorkspaceWrite)
        } else {
            access
        };
        let inner_access = if self.configured.linux.is_some() || self.configured.windows.is_some() {
            inner_access.without(ToolScope::WorkspaceShell)
        } else {
            inner_access
        };
        let inner = self.inner.open_scoped(invocation, inner_access).await?;
        let configured = ConfiguredTools {
            workspace: self
                .configured
                .workspace
                .clone()
                .filter(|_| reads || writes),
            linux: self.configured.linux.clone().filter(|_| shell),
            windows: self.configured.windows.clone().filter(|_| shell),
        };
        let workspace_specs = if configured.workspace.is_some() {
            Workspace::specs()
                .into_iter()
                .filter(|spec| match spec.name.as_str() {
                    workspace::EDIT => writes,
                    workspace::INSTRUCTIONS => reads || writes,
                    _ => reads,
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let mut specs = inner.specs().to_vec();
        specs.extend(workspace_specs.iter().cloned());
        specs.extend(
            configured
                .linux
                .iter()
                .chain(&configured.windows)
                .map(ShellSandbox::spec),
        );
        Ok(Box::new(NativeRun {
            inner,
            configured,
            workspace_specs,
            specs,
        }))
    }
}

impl NativeRun {
    fn shell(&self, name: &str) -> Option<&ShellSandbox> {
        match name {
            sandbox::LINUX_TOOL => self.configured.linux.as_ref(),
            sandbox::WINDOWS_TOOL => self.configured.windows.as_ref(),
            _ => None,
        }
    }
}

#[async_trait]
impl ToolSet for NativeRun {
    fn specs(&self) -> &[ToolSpec] {
        &self.specs
    }

    fn requires_tool_consent(&self, name: &str) -> bool {
        self.workspace_specs.iter().any(|spec| spec.name == name)
            || self.inner.requires_tool_consent(name)
    }

    async fn take_vision_frame(&self) -> Option<crate::computer::VisionFrame> {
        self.inner.take_vision_frame().await
    }

    async fn prepare_action(&self, request: &ToolRequest<'_>) -> Result<PreparedAction, Problem> {
        if let Some(shell) = self.shell(request.name) {
            let args = shell.review(request.arguments.clone())?;
            if !args.files.is_empty() && self.configured.workspace.is_none() {
                return Err(problem(
                    "workspace_permission_required",
                    "The shell needs a configured workspace and a workspace scope to copy files.",
                ));
            }
            let workspace = self
                .configured
                .workspace
                .as_ref()
                .filter(|_| !args.files.is_empty())
                .map_or_else(
                    || "Disposable sandbox".into(),
                    |(_, path)| path.display().to_string(),
                );
            return Ok(PreparedAction {
                action: ApprovalAction::ShellCommand {
                    workspace,
                    cwd: if request.name == sandbox::WINDOWS_TOOL {
                        r"C:\sandbox\work".into()
                    } else {
                        "/sandbox/work".into()
                    },
                    destructive: destructive_command(&args.command),
                    command: args.command,
                    network: "none".into(),
                    timeout_seconds: args.timeout_seconds.expect("reviewed shell deadline"),
                    input_files: args.files,
                },
                binding: None,
            });
        }
        if request.name == workspace::EDIT
            && let Some((workspace, root)) = &self.configured.workspace
        {
            let path = argument(request, "path")?;
            let before = argument(request, "old_text")?;
            let after = argument(request, "new_text")?;
            let digest = workspace.edit_digest(path).await?;
            return Ok(PreparedAction {
                action: ApprovalAction::FileEdit {
                    workspace: root.display().to_string(),
                    path: path.into(),
                    before: Some(before.into()),
                    after: after.into(),
                    expected_sha256: Some(digest.clone()),
                },
                binding: Some(digest),
            });
        }
        self.inner.prepare_action(request).await
    }

    async fn call_approved(
        &self,
        mut request: ToolRequest<'_>,
        binding: Option<String>,
    ) -> Result<Value, Problem> {
        if let Some(shell) = self.shell(request.name) {
            return shell
                .run(
                    request.invocation.run_id,
                    request.arguments,
                    self.configured
                        .workspace
                        .as_ref()
                        .map(|(workspace, _)| workspace.clone()),
                    std::pin::pin!(pending()),
                )
                .await;
        }
        if request.name == workspace::EDIT
            && let Some((workspace, _)) = &self.configured.workspace
        {
            let digest = binding.ok_or_else(review_required)?;
            request
                .arguments
                .insert("expected_sha256".into(), digest.into());
            return workspace.call(request.name, request.arguments).await;
        }
        self.inner.call_approved(request, binding).await
    }

    async fn call(&self, request: ToolRequest<'_>) -> Result<Value, Problem> {
        if request.name == workspace::EDIT || self.shell(request.name).is_some() {
            return Err(review_required());
        }
        if self
            .workspace_specs
            .iter()
            .any(|spec| spec.name == request.name)
            && let Some((workspace, _)) = &self.configured.workspace
        {
            return workspace.call(request.name, request.arguments).await;
        }
        self.inner.call(request).await
    }

    async fn close(&self) {
        self.inner.close().await;
    }
}

fn review_required() -> Problem {
    problem("approval_required", "Review this exact action first.")
}

fn argument<'a>(request: &'a ToolRequest<'_>, key: &str) -> Result<&'a str, Problem> {
    request
        .arguments
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| {
            problem(
                "invalid_tool_arguments",
                "Supply the exact path and replacement text.",
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::McpConnector;
    use serde_json::json;
    use uuid::Uuid;

    #[tokio::test]
    async fn workspace_revision_is_checked_again_after_review() {
        let root =
            std::env::temp_dir().join(format!("adlamrub-native-workspace-{}", Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let file = root.join("note.txt");
        std::fs::write(root.join("AGENTS.md"), "Use UTF-8 text.").unwrap();
        std::fs::write(&file, "original\n").unwrap();
        let wrapper = NativeTools::new(
            Box::new(McpConnector::new(vec![]).unwrap()),
            Some(&root),
            None,
            None,
            None,
        )
        .await
        .unwrap();
        let invocation = Invocation {
            session_id: Uuid::new_v4(),
            run_id: Uuid::new_v4(),
        };
        let tools = wrapper
            .open_scoped(invocation, ToolAccess::ask())
            .await
            .unwrap();
        let request = |name: &'static str, arguments: Value| ToolRequest {
            invocation,
            call_id: "native-fixture",
            name,
            arguments: arguments.as_object().unwrap().clone(),
        };
        let instructions = tools
            .call(request(workspace::INSTRUCTIONS, json!({"path":"note.txt"})))
            .await
            .unwrap();
        let edit = || {
            request(
                workspace::EDIT,
                json!({
                    "path":"note.txt","old_text":"original","new_text":"approved","instructions_revision":instructions["revision"],
                }),
            )
        };
        assert_eq!(
            tools.call(edit()).await.unwrap_err().code,
            "approval_required"
        );
        let reviewed = tools.prepare_action(&edit()).await.unwrap();
        std::fs::write(&file, "original\nconcurrent update\n").unwrap();
        assert_eq!(
            tools
                .call_approved(edit(), reviewed.binding)
                .await
                .unwrap_err()
                .code,
            "workspace_edit_conflict"
        );
        let reviewed = tools.prepare_action(&edit()).await.unwrap();
        tools.call_approved(edit(), reviewed.binding).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "approved\nconcurrent update\n"
        );
        tools.close().await;
        std::fs::remove_dir_all(root).unwrap();
    }
}
