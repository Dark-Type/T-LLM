use std::{
    hash::{DefaultHasher, Hash, Hasher},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use burmalda_contracts::Problem;
use cap_std::{
    ambient_authority,
    fs::{Dir, File, Metadata, OpenOptions},
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::{
    agent::{ToolSpec, problem},
    skills,
};

const TREE: &str = "workspace_tree";
const READ: &str = "workspace_read";
pub(crate) const EDIT: &str = "workspace_edit";
pub(crate) const INSTRUCTIONS: &str = "workspace_instructions";
const SKILLS: &str = "workspace_skills_list";
const INSTRUCTION_BYTES: usize = 12 * 1024;
const AGENTS_FILE: &str = "AGENTS.md";
const READ_BYTES: usize = 2048;
const EDIT_BYTES: usize = 1024 * 1024;
const TREE_BYTES: usize = 12 * 1024;
const MAX_ENTRIES: usize = 128;
const MAX_DEPTH: u8 = 5;

#[derive(Clone)]
pub(crate) struct Workspace {
    pub(crate) root: Arc<Dir>,
    edits: Arc<Mutex<()>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TreeArgs {
    #[serde(default = "root_path")]
    path: String,
    #[serde(default = "default_depth")]
    depth: u8,
}

fn root_path() -> String {
    ".".into()
}
fn default_depth() -> u8 {
    2
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    path: String,
    #[serde(default)]
    offset: u64,
    #[serde(default)]
    skill: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditArgs {
    path: String,
    old_text: String,
    new_text: String,
    #[serde(default)]
    instructions_revision: Option<String>,
    #[serde(default)]
    expected_sha256: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InstructionsArgs {
    path: String,
}

#[derive(Hash, Serialize)]
struct InstructionFile {
    path: String,
    content: String,
}

impl Workspace {
    pub(crate) fn open(root: &Path) -> io::Result<Self> {
        Ok(Self {
            root: Arc::new(Dir::open_ambient_dir(root, ambient_authority())?),
            edits: Arc::new(Mutex::new(())),
        })
    }

    pub(crate) fn specs() -> [ToolSpec; 6] {
        let path = json!({"type":"string","description":"Path relative to the workspace root, using forward slashes."});
        [
            ToolSpec {
                name: TREE.into(),
                description: "List files and subdirectories of a workspace directory. Each entry has a workspace-relative path and a kind. Start at '.' to see the workspace root.".into(),
                parameters: json!({"type":"object","properties":{
                    "path":path,"depth":{"type":"integer","minimum":1,"maximum":MAX_DEPTH,"default":2}
                },"additionalProperties":false}),
            },
            ToolSpec {
                name: READ.into(),
                description: "Read a UTF-8 file. For a skill reference, pass its skill name and the path written in SKILL.md. Pass next_offset to continue reading.".into(),
                parameters: json!({"type":"object","properties":{
                    "path":{"type":"string","description":"Forward-slash path relative to the workspace root, or relative to the skill when provided."},
                    "offset":{"type":"integer","minimum":0,"default":0},
                    "skill":{"type":"string","description":"Skill name for paths relative to that skill directory."}
                },"required":["path"],"additionalProperties":false}),
            },
            ToolSpec {
                name: EDIT.into(),
                description: "Replace one unique text fragment in a UTF-8 workspace file. Read the file and load workspace_instructions for the exact target path before editing.".into(),
                parameters: json!({"type":"object","properties":{
                    "path":path,"old_text":{"type":"string","minLength":1},"new_text":{"type":"string"},
                    "instructions_revision":{"type":["string","null"],"description":"Revision, including null when returned by workspace_instructions for this path."}
                },"required":["path","old_text","new_text","instructions_revision"],"additionalProperties":false}),
            },
            ToolSpec {
                name: INSTRUCTIONS.into(),
                description: "Load applicable AGENTS.md files for a workspace file or directory. Apply them in returned order, with the closest file winning conflicts. For edits, use the exact target file path.".into(),
                parameters: json!({"type":"object","properties":{"path":path},
                    "required":["path"],"additionalProperties":false}),
            },
            skills::spec(),
            ToolSpec {
                name: SKILLS.into(),
                description: "List available workspace skills by name and description before activating one.".into(),
                parameters: json!({"type":"object","properties":{},"additionalProperties":false}),
            },
        ]
    }

    pub(crate) async fn call(
        &self,
        name: &str,
        arguments: Map<String, Value>,
    ) -> Result<Value, Problem> {
        if name == SKILLS {
            return self.skill_catalog().await;
        }
        let workspace = self.clone();
        let name = match name {
            TREE => TREE,
            READ => READ,
            EDIT => EDIT,
            INSTRUCTIONS => INSTRUCTIONS,
            skills::ACTIVATE => skills::ACTIVATE,
            _ => {
                return Err(problem(
                    "unknown_tool",
                    "The requested tool is unavailable.",
                ));
            }
        };
        tokio::task::spawn_blocking(move || {
            let args = Value::Object(arguments);
            match name {
                TREE => workspace.tree(serde_json::from_value(args).map_err(|_| invalid_args())?),
                READ => workspace.read(serde_json::from_value(args).map_err(|_| invalid_args())?),
                INSTRUCTIONS => workspace
                    .instructions(serde_json::from_value(args).map_err(|_| invalid_args())?),
                skills::ACTIVATE => workspace
                    .activate_skill(serde_json::from_value(args).map_err(|_| invalid_args())?),
                _ => workspace.edit(serde_json::from_value(args).map_err(|_| invalid_args())?),
            }
        })
        .await
        .unwrap_or_else(|_| Err(problem("internal", "Workspace operation failed.")))
    }

    fn instructions(&self, args: InstructionsArgs) -> Result<Value, Problem> {
        let path = relative_path(&args.path)?;
        let resolved = self.root.canonicalize(&path).map_err(access_error)?;
        let directory = if self
            .root
            .metadata(&resolved)
            .map_err(access_error)?
            .is_dir()
        {
            resolved.as_path()
        } else {
            resolved.parent().unwrap_or(Path::new(""))
        };
        let (files, revision) = self.instruction_chain(directory)?;
        Ok(json!({"files":files,"revision":revision}))
    }

    fn instruction_chain(
        &self,
        directory: &Path,
    ) -> Result<(Vec<InstructionFile>, Option<String>), Problem> {
        let directory = if directory == Path::new(".") {
            Path::new("")
        } else {
            directory
        };
        let mut ancestors: Vec<_> = directory
            .ancestors()
            .filter(|path| !path.as_os_str().is_empty() && *path != Path::new("."))
            .collect();
        ancestors.push(Path::new(""));
        let mut files = Vec::new();
        let mut bytes = 0;
        for dir in ancestors.into_iter().rev() {
            if let Some(file) = self.instruction_file(&dir.join(AGENTS_FILE))? {
                bytes += serde_json::to_vec(&file)
                    .expect("instructions serialize")
                    .len()
                    + 1;
                if bytes > INSTRUCTION_BYTES {
                    return Err(instruction_limit());
                }
                files.push(file);
            }
        }
        let revision = (!files.is_empty()).then(|| {
            let mut hasher = DefaultHasher::new();
            directory.components().collect::<Vec<_>>().hash(&mut hasher);
            files.hash(&mut hasher);
            format!("agents-{:016x}", hasher.finish())
        });
        Ok((files, revision))
    }

    fn instruction_file(&self, path: &Path) -> Result<Option<InstructionFile>, Problem> {
        match self.root.symlink_metadata(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(access_error(error)),
            Ok(_) => {}
        }
        let (file, _) = self.open_file(path, false)?;
        let mut bytes = Vec::new();
        file.take((INSTRUCTION_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(access_error)?;
        if bytes.len() > INSTRUCTION_BYTES {
            return Err(instruction_limit());
        }
        let content = String::from_utf8(bytes).map_err(|_| invalid_text())?;
        if content.contains('\0') {
            return Err(invalid_text());
        }
        Ok(Some(InstructionFile {
            path: path.to_string_lossy().replace('\\', "/"),
            content,
        }))
    }

    fn tree(&self, args: TreeArgs) -> Result<Value, Problem> {
        let path = relative_path(&args.path)?;
        if !(1..=MAX_DEPTH).contains(&args.depth) {
            return Err(invalid_args());
        }
        let mut entries = Vec::new();
        let mut budget = TREE_BYTES;
        let truncated = self.list(&path, args.depth, &mut entries, &mut budget)?;
        Ok(json!({"path":args.path,"entries":entries,"truncated":truncated}))
    }

    fn list(
        &self,
        path: &Path,
        depth: u8,
        entries: &mut Vec<Value>,
        budget: &mut usize,
    ) -> Result<bool, Problem> {
        let mut children = Vec::new();
        let mut truncated = false;
        for (index, entry) in self.root.read_dir(path).map_err(access_error)?.enumerate() {
            if index == MAX_ENTRIES {
                truncated = true;
                break;
            }
            let entry = entry.map_err(access_error)?;
            let name = entry.file_name();
            let Some(name) = name.to_str().filter(|name| portable_component(name)) else {
                continue;
            };
            let kind = entry.file_type().map_err(access_error)?;
            let label = if kind.is_symlink() {
                "symlink"
            } else if kind.is_dir() {
                "directory"
            } else if kind.is_file() {
                "file"
            } else {
                "other"
            };
            children.push((name.to_owned(), label));
        }
        children.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        for (name, kind) in children {
            let child = if path == Path::new(".") {
                PathBuf::from(&name)
            } else {
                path.join(&name)
            };
            let display = child
                .components()
                .map(|part| part.as_os_str().to_str().expect("validated UTF-8 path"))
                .collect::<Vec<_>>()
                .join("/");
            let entry = json!({"path": display, "kind": kind});
            let size = entry.to_string().len() + 1;
            if entries.len() == MAX_ENTRIES || size > *budget {
                return Ok(true);
            }
            *budget -= size;
            entries.push(entry);
            if kind == "directory" && depth > 1 {
                truncated |= self.list(&child, depth - 1, entries, budget)?;
            }
        }
        Ok(truncated)
    }

    fn read(&self, args: ReadArgs) -> Result<Value, Problem> {
        let path = relative_path(&args.path)?;
        let skill_root = args
            .skill
            .as_deref()
            .map(|name| self.skill_root(name))
            .transpose()?;
        let root = skill_root.as_ref().unwrap_or(&self.root);
        let (mut file, metadata) = Self::open_scoped_file(root, &path, false)?;
        if args.offset > metadata.len() {
            return Err(invalid_args());
        }
        file.seek(SeekFrom::Start(args.offset))
            .map_err(access_error)?;
        let mut bytes = Vec::with_capacity(READ_BYTES + 1);
        file.take((READ_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(access_error)?;
        let has_more = bytes.len() > READ_BYTES;
        let page = &bytes[..bytes.len().min(READ_BYTES)];
        let content = match std::str::from_utf8(page) {
            Ok(content) => content,
            Err(error) if has_more && error.error_len().is_none() => {
                std::str::from_utf8(&page[..error.valid_up_to()]).expect("valid UTF-8 prefix")
            }
            Err(_) => return Err(invalid_text()),
        };
        if content.contains('\0') {
            return Err(invalid_text());
        }
        let next_offset = has_more.then(|| args.offset + content.len() as u64);
        Ok(json!({"path":args.path,"content":content,"next_offset":next_offset}))
    }

    pub(crate) fn open_file(&self, path: &Path, edit: bool) -> Result<(File, Metadata), Problem> {
        Self::open_scoped_file(&self.root, path, edit)
    }

    fn open_scoped_file(root: &Dir, path: &Path, edit: bool) -> Result<(File, Metadata), Problem> {
        let metadata = if edit {
            root.symlink_metadata(path)
        } else {
            root.metadata(path)
        }
        .map_err(access_error)?;
        if !metadata.is_file() {
            return Err(not_file());
        }
        let mut options = OpenOptions::new();
        options.read(true).write(edit);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NONBLOCK | if edit { libc::O_NOFOLLOW } else { 0 });
        }
        let file = root.open_with(path, &options).map_err(access_error)?;
        let metadata = file.metadata().map_err(access_error)?;
        if !metadata.is_file() {
            return Err(not_file());
        }
        Ok((file, metadata))
    }

    fn edit(&self, args: EditArgs) -> Result<Value, Problem> {
        if args.old_text.is_empty() || args.old_text.contains('\0') || args.new_text.contains('\0')
        {
            return Err(invalid_args());
        }
        if args.old_text.len().max(args.new_text.len()) > EDIT_BYTES {
            return Err(edit_limit());
        }
        let path = relative_path(&args.path)?;
        let _edit = self
            .edits
            .lock()
            .map_err(|_| problem("internal", "Workspace edit lock failed."))?;
        let (original, metadata) = self.edit_snapshot(&path)?;
        if args
            .expected_sha256
            .as_ref()
            .is_some_and(|expected| expected != &digest(&original))
        {
            return Err(problem(
                "workspace_edit_conflict",
                "The approved file changed. Read it and request a new edit approval.",
            ));
        }
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let scope = self.root.canonicalize(parent).map_err(access_error)?;
        let (_, revision) = self.instruction_chain(&scope)?;
        if revision != args.instructions_revision {
            return Err(instructions_required());
        }
        let Some(start) = original.find(&args.old_text) else {
            return Err(problem(
                "workspace_edit_no_match",
                "The requested fragment was not found. Read the current file before editing.",
            ));
        };
        let after_first_character = start
            + args
                .old_text
                .chars()
                .next()
                .expect("nonempty fragment")
                .len_utf8();
        if original[after_first_character..].contains(&args.old_text) {
            return Err(problem(
                "workspace_edit_ambiguous",
                "The fragment matches more than once. Include more surrounding text.",
            ));
        }
        let length = original.len() - args.old_text.len() + args.new_text.len();
        if length > EDIT_BYTES {
            return Err(edit_limit());
        }
        if args.old_text == args.new_text {
            return Ok(json!({"path":args.path,"changed":false,"bytes":length}));
        }
        let temp = path.with_file_name(format!(".burmalda-edit-{}.tmp", Uuid::new_v4().simple()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = self.root.open_with(&temp, &options).map_err(access_error)?;
        let result = (|| {
            file.write_all(&original.as_bytes()[..start])
                .map_err(access_error)?;
            file.write_all(args.new_text.as_bytes())
                .map_err(access_error)?;
            file.write_all(&original.as_bytes()[start + args.old_text.len()..])
                .map_err(access_error)?;
            let permissions = metadata.permissions();
            #[cfg(unix)]
            let permissions = {
                use cap_std::fs::PermissionsExt;
                cap_std::fs::Permissions::from_mode(permissions.mode() & 0o777)
            };
            file.set_permissions(permissions).map_err(access_error)?;
            file.sync_all().map_err(access_error)?;
            drop(file);
            let (current, _) = self.edit_snapshot(&path)?;
            if current != original {
                return Err(problem(
                    "workspace_edit_conflict",
                    "The file changed during the edit. Read it again before retrying.",
                ));
            }
            let current_scope = self.root.canonicalize(parent).map_err(access_error)?;
            if self.instruction_chain(&current_scope)?.1 != revision {
                return Err(instructions_required());
            }
            self.root
                .rename(&temp, &self.root, &path)
                .map_err(access_error)
        })();
        if result.is_err() {
            let _ = self.root.remove_file(&temp);
        }
        result?;
        Ok(json!({"path":args.path,"changed":true,"bytes":length}))
    }

    fn edit_snapshot(&self, path: &Path) -> Result<(String, Metadata), Problem> {
        let (file, metadata) = self.open_file(path, true)?;
        if metadata.len() > EDIT_BYTES as u64 {
            return Err(edit_limit());
        }
        let mut bytes = Vec::new();
        file.take((EDIT_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(access_error)?;
        if bytes.len() > EDIT_BYTES {
            return Err(edit_limit());
        }
        let content = String::from_utf8(bytes).map_err(|_| invalid_text())?;
        if content.contains('\0') {
            return Err(invalid_text());
        }
        Ok((content, metadata))
    }

    pub(crate) async fn edit_digest(&self, path: &str) -> Result<String, Problem> {
        let path = relative_path(path)?;
        let workspace = self.clone();
        tokio::task::spawn_blocking(move || {
            let (original, _) = workspace.edit_snapshot(&path)?;
            Ok(digest(&original))
        })
        .await
        .map_err(|_| problem("internal", "Could not check the file revision."))?
    }
}

fn digest(content: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(content.as_bytes()))
}

fn not_file() -> Problem {
    problem("workspace_not_file", "The path must be a regular file.")
}

fn edit_limit() -> Problem {
    problem(
        "workspace_edit_limit",
        "Workspace edits support files up to 1 MiB.",
    )
}

fn instruction_limit() -> Problem {
    problem(
        "workspace_instructions_limit",
        "Applicable AGENTS.md files exceed the workspace instruction limit.",
    )
}

fn instructions_required() -> Problem {
    problem(
        "workspace_instructions_required",
        "Load workspace_instructions for the target file and retry with its current revision.",
    )
}

pub(crate) fn relative_path(path: &str) -> Result<PathBuf, Problem> {
    if path == "." || (path.len() <= 1024 && path.split('/').all(portable_component)) {
        return Ok(path.into());
    }
    Err(problem(
        "invalid_workspace_path",
        "Use a workspace-relative path without parent components.",
    ))
}

pub(crate) fn portable_component(part: &str) -> bool {
    if part.is_empty()
        || part.ends_with(['.', ' '])
        || part.contains(['\\', ':'])
        || part.chars().any(char::is_control)
    {
        return false;
    }
    #[cfg(windows)]
    {
        let stem = part
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_ascii_uppercase();
        if matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|number| {
                matches!(
                    number,
                    "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        {
            return false;
        }
    }
    true
}

fn invalid_args() -> Problem {
    problem(
        "invalid_tool_arguments",
        "Invalid workspace tool arguments.",
    )
}

fn invalid_text() -> Problem {
    problem(
        "workspace_invalid_text",
        "The workspace file must contain valid UTF-8 text.",
    )
}

pub(crate) fn access_error(error: io::Error) -> Problem {
    if error.kind() == io::ErrorKind::NotFound {
        return problem("workspace_not_found", "The workspace path was not found.");
    }
    problem(
        "workspace_access",
        "The workspace path could not be accessed.",
    )
}
