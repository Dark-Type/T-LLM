use std::{
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use adlamrub_contracts::Problem;
#[cfg(unix)]
use cap_std::fs::MetadataExt;
use cap_std::{
    ambient_authority,
    fs::{Dir, File, OpenOptions},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::protocol::{MAX_FILE_BYTES, Operation, problem};

const MAX_TREE_ENTRIES: usize = 64;
const MAX_SKILLS: usize = 32;
const MAX_METADATA_BYTES: usize = 4096;
const SKILL_ROOTS: [&str; 2] = [".agents/skills", "skills"];

type Result<T> = std::result::Result<T, Problem>;

pub(crate) struct Workspace {
    root: Dir,
}

impl Workspace {
    pub(crate) fn open(root: &Path) -> Result<Self> {
        Ok(Self {
            root: Dir::open_ambient_dir(root, ambient_authority()).map_err(io_error)?,
        })
    }

    pub(crate) fn apply(&self, operation: Operation) -> Result<Value> {
        match operation {
            Operation::Tree { path, depth } => self.tree(&path, depth),
            Operation::ReadText { path } => self.read(&path),
            Operation::WriteText {
                path,
                text,
                expected_sha256,
            } => self.write(&path, &text, expected_sha256.as_deref()),
            Operation::Instructions { path } => self.instructions(&path),
            Operation::SkillsList {} => self.skills(),
            Operation::SkillActivate { name } => self.activate(&name),
            Operation::RunShell { .. } | Operation::CompileSavedRust(_) => {
                unreachable!("command output is captured by the launcher")
            }
            Operation::PreviewWrite {
                path,
                text,
                expected_sha256,
            } => {
                let relative = relative(&path)?;
                let (dir, name) = self.parent(&relative)?;
                let before = Self::review_edit(&dir, name, &text, expected_sha256.as_deref())?
                    .map(|(text, _)| text);
                Ok(json!({"before": before}))
            }
            Operation::PreviewShell { command, cwd } => {
                self.shell_directory(&command, &cwd)?;
                Ok(json!({}))
            }
        }
    }

    fn directory(&self, path: &Path) -> Result<Dir> {
        let mut dir = self.root.try_clone().map_err(io_error)?;
        for component in path {
            let meta = dir.symlink_metadata(component).map_err(io_error)?;
            if meta.is_symlink() {
                return Err(invalid_path());
            }
            dir = dir.open_dir(component).map_err(io_error)?;
        }
        Ok(dir)
    }

    fn tree(&self, path: &str, depth: u8) -> Result<Value> {
        if depth > 5 {
            return Err(problem(
                "workspace_invalid_depth",
                "Tree depth must be between 0 and 5.",
            ));
        }
        let directory = self.directory(&relative(path)?)?;
        let mut remaining = MAX_TREE_ENTRIES;
        let (entries, truncated) = tree_entries(&directory, depth, &mut remaining)?;
        Ok(json!({"path":path,"entries":entries,"truncated":truncated}))
    }

    fn read(&self, path: &str) -> Result<Value> {
        let relative = relative(path)?;
        let (dir, name) = self.parent(&relative)?;
        let file = read_text(open_file(&dir, name)?, MAX_FILE_BYTES)?;
        Ok(json!({"path":path,"sha256":digest(&file),"text":file}))
    }

    fn parent<'a>(&self, path: &'a Path) -> Result<(Dir, &'a Path)> {
        let name = path.file_name().ok_or_else(invalid_path)?;
        let dir = self.directory(path.parent().ok_or_else(invalid_path)?)?;
        Ok((dir, Path::new(name)))
    }

    fn write(&self, path: &str, text: &str, expected: Option<&str>) -> Result<Value> {
        let relative = relative(path)?;
        let (dir, name) = self.parent(&relative)?;
        let permissions =
            Self::review_edit(&dir, name, text, expected)?.map(|(_, permissions)| permissions);
        let temp = format!(".adlamrub-edit-{}", Uuid::new_v4());
        let mut file = dir
            .open_with(&temp, OpenOptions::new().write(true).create_new(true))
            .map_err(io_error)?;
        let result = (|| {
            file.write_all(text.as_bytes()).map_err(io_error)?;
            if let Some(permissions) = permissions {
                file.set_permissions(permissions).map_err(io_error)?;
            }
            file.sync_all().map_err(io_error)?;
            drop(file);
            if expected.is_some() {
                dir.rename(&temp, &dir, name).map_err(io_error)
            } else {
                // A concurrent creator keeps its file.
                dir.hard_link(&temp, &dir, name).map_err(|error| {
                    if error.kind() == io::ErrorKind::AlreadyExists {
                        conflict()
                    } else {
                        io_error(error)
                    }
                })
            }
        })();
        let _ = dir.remove_file(&temp);
        result?;
        Ok(json!({"path":path,"sha256":digest(text)}))
    }

    fn review_edit(
        dir: &Dir,
        name: &Path,
        text: &str,
        expected: Option<&str>,
    ) -> Result<Option<(String, cap_std::fs::Permissions)>> {
        if text.len() > MAX_FILE_BYTES {
            return Err(problem(
                "workspace_file_too_large",
                "Workspace file exceeds 8 KiB.",
            ));
        }
        match dir.symlink_metadata(name) {
            Ok(meta) => {
                if !meta.is_file() || meta.is_symlink() {
                    return Err(invalid_path());
                }
                let existing = read_text(open_file(dir, name)?, MAX_FILE_BYTES)?;
                if expected != Some(digest(&existing).as_str()) {
                    return Err(conflict());
                }
                Ok(Some((existing, meta.permissions())))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound && expected.is_none() => Ok(None),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Err(conflict()),
            Err(error) => Err(io_error(error)),
        }
    }

    fn instructions(&self, path: &str) -> Result<Value> {
        let target = relative(path)?;
        let directory = match self
            .root
            .symlink_metadata(if target.as_os_str().is_empty() {
                Path::new(".")
            } else {
                &target
            }) {
            Ok(meta) if meta.is_dir() => target.as_path(),
            Ok(meta) if meta.is_symlink() => return Err(invalid_path()),
            Ok(_) => target.parent().ok_or_else(invalid_path)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                target.parent().ok_or_else(invalid_path)?
            }
            Err(error) => return Err(io_error(error)),
        };
        let mut directories: Vec<_> = directory.ancestors().collect();
        directories.reverse();
        let mut total_bytes = 0;
        let mut entries = Vec::new();
        for path in directories {
            let dir = self.directory(path)?;
            if let Some(file) = optional_file(&dir, Path::new("AGENTS.md"))? {
                let text = read_text(file, MAX_FILE_BYTES - total_bytes)?;
                total_bytes += text.len();
                entries.push(json!({"path":path.join("AGENTS.md"),"text":text}));
            }
        }
        Ok(
            json!({"entries":entries,"precedence":"later entries take precedence for conflicting instructions"}),
        )
    }

    fn skills(&self) -> Result<Value> {
        let mut skills = std::collections::BTreeMap::new();
        let mut truncated = false;
        for root in SKILL_ROOTS {
            let Some(dir) = self.skill_root(root)? else {
                continue;
            };
            // Collect a bounded directory window before sorting its entries.
            let mut names = Vec::new();
            for entry in dir.entries().map_err(io_error)? {
                if names.len() >= MAX_SKILLS {
                    truncated = true;
                    break;
                }
                let entry = entry.map_err(io_error)?;
                if entry.file_type().map_err(io_error)?.is_dir()
                    && let Ok(name) = entry.file_name().into_string()
                    && valid_skill_name(&name)
                {
                    names.push(name);
                }
            }
            names.sort();
            for name in names {
                if skills.contains_key(&name) {
                    continue;
                }
                if skills.len() >= MAX_SKILLS {
                    truncated = true;
                    break;
                }
                if let Some((metadata, _)) = self.skill_file(root, &name)? {
                    skills.insert(
                        name,
                        json!({"name":metadata.name,"description":metadata.description,
                        "path":format!("{root}/{}/SKILL.md", metadata.name)}),
                    );
                }
            }
        }
        Ok(json!({"skills":skills.into_values().collect::<Vec<_>>(),"truncated":truncated}))
    }

    fn activate(&self, name: &str) -> Result<Value> {
        if !valid_skill_name(name) {
            return Err(problem(
                "invalid_skill",
                "Use the name of a discovered skill.",
            ));
        }
        for root in SKILL_ROOTS {
            if self.skill_root(root)?.is_some()
                && let Some((metadata, body)) = self.skill_file(root, name)?
            {
                return Ok(
                    json!({"name":metadata.name,"description":metadata.description,
                    "path":format!("{root}/{name}/SKILL.md"),"instructions":read_text(body, MAX_FILE_BYTES)?}),
                );
            }
        }
        Err(problem("skill_not_found", "The skill was not found."))
    }

    fn skill_root(&self, root: &str) -> Result<Option<Dir>> {
        let path = Path::new(root);
        match self.root.symlink_metadata(path) {
            Ok(meta) if meta.is_dir() => self.directory(path).map(Some),
            Ok(_) => Err(invalid_path()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(io_error(error)),
        }
    }

    fn skill_file(
        &self,
        root: &str,
        name: &str,
    ) -> Result<Option<(SkillMetadata, BufReader<File>)>> {
        let path = Path::new(root).join(name);
        match self.root.symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => (),
            Ok(_) => return Err(invalid_path()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(io_error(error)),
        }
        let dir = self.directory(&path)?;
        let Some(file) = optional_file(&dir, Path::new("SKILL.md"))? else {
            return Ok(None);
        };
        let mut reader = BufReader::new(file);
        let metadata = frontmatter(&mut reader)?;
        if metadata.name != name
            || metadata.description.trim().is_empty()
            || metadata.description.chars().count() > 1024
        {
            return Err(problem(
                "invalid_skill",
                "The skill requires a matching name and a description of up to 1024 characters.",
            ));
        }
        Ok(Some((metadata, reader)))
    }

    pub(crate) fn shell(&self, command: &str, cwd: &str, workspace_path: &Path) -> Result<i32> {
        let path = self.shell_directory(command, cwd)?;
        let status = Command::new("/bin/bash")
            .args(["--noprofile", "--norc", "-c", command])
            .current_dir(workspace_path.join(path))
            .env_clear()
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .env("HOME", "/tmp")
            .env("LANG", "C.UTF-8")
            .stdin(Stdio::null())
            .status()
            .map_err(io_error)?;
        Ok(status.code().unwrap_or(1))
    }

    fn shell_directory(&self, command: &str, cwd: &str) -> Result<PathBuf> {
        if command.trim().is_empty() || command.len() > 4096 || command.contains('\0') {
            return Err(problem(
                "invalid_shell_command",
                "Supply a Bash command of up to 4096 bytes.",
            ));
        }
        let path = relative(cwd)?;
        self.directory(&path)?;
        Ok(path)
    }
}

fn relative(input: &str) -> Result<PathBuf> {
    if input == "." {
        return Ok(PathBuf::new());
    }
    if input.len() > 512
        || input.contains(['\\', ':', '\0'])
        || input.split('/').any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(invalid_path());
    }
    Ok(input.into())
}

fn tree_entries(dir: &Dir, depth: u8, remaining: &mut usize) -> Result<(Vec<Value>, bool)> {
    let mut entries = Vec::new();
    for entry in dir.entries().map_err(io_error)?.take(*remaining + 1) {
        let entry = entry.map_err(io_error)?;
        let kind = entry.file_type().map_err(io_error)?;
        entries.push((
            entry.file_name().to_string_lossy().into_owned(),
            kind,
            entry,
        ));
    }
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    let mut nodes = Vec::new();
    let mut truncated = false;
    for (name, kind, entry) in entries {
        if *remaining == 0 {
            truncated = true;
            break;
        }
        *remaining -= 1;
        let ty = if kind.is_dir() {
            "directory"
        } else if kind.is_file() {
            "file"
        } else if kind.is_symlink() {
            "symlink"
        } else {
            "other"
        };
        if kind.is_dir() && depth > 0 {
            let (children, omitted) =
                tree_entries(&entry.open_dir().map_err(io_error)?, depth - 1, remaining)?;
            truncated |= omitted;
            nodes.push(json!({"name":name,"kind":ty,"children":children}));
        } else {
            nodes.push(json!({"name":name,"kind":ty}));
        }
    }
    Ok((nodes, truncated))
}

fn optional_file(dir: &Dir, name: &Path) -> Result<Option<File>> {
    match dir.symlink_metadata(name) {
        Ok(meta) if meta.is_file() && !meta.is_symlink() => {
            let file = dir.open(name).map_err(io_error)?;
            #[cfg(unix)]
            if file.metadata().map_err(io_error)?.nlink() != 1 {
                return Err(invalid_path());
            }
            Ok(Some(file))
        }
        Ok(_) => Err(invalid_path()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_error(error)),
    }
}

fn open_file(dir: &Dir, name: &Path) -> Result<File> {
    optional_file(dir, name)?
        .ok_or_else(|| problem("workspace_not_found", "The workspace path was not found."))
}

fn read_text(reader: impl Read, limit: usize) -> Result<String> {
    let mut bytes = Vec::new();
    reader
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    if bytes.len() > limit {
        return Err(problem(
            "workspace_file_too_large",
            "Workspace text exceeds the read limit.",
        ));
    }
    String::from_utf8(bytes).map_err(|_| {
        problem(
            "workspace_invalid_encoding",
            "Workspace files must be UTF-8 text.",
        )
    })
}

#[derive(Deserialize)]
struct SkillMetadata {
    name: String,
    description: String,
}

fn frontmatter(reader: &mut impl BufRead) -> Result<SkillMetadata> {
    let invalid = || {
        problem(
            "invalid_skill_metadata",
            "SKILL.md requires bounded YAML frontmatter.",
        )
    };
    let mut limited = reader.take(MAX_METADATA_BYTES as u64);
    let mut line = String::new();
    limited.read_line(&mut line).map_err(|_| invalid())?;
    if line.trim_end() != "---" {
        return Err(invalid());
    }
    let mut yaml = String::new();
    loop {
        line.clear();
        if limited.read_line(&mut line).map_err(|_| invalid())? == 0 {
            return Err(invalid());
        }
        if line.trim_end() == "---" {
            let options = serde_saphyr::options! {
                budget: serde_saphyr::budget! { max_depth: 16, max_events: 1024 },
            };
            return serde_saphyr::from_str_with_options(&yaml, options).map_err(|_| invalid());
        }
        yaml.push_str(&line);
    }
}

fn valid_skill_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
        && name
            .bytes()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == b'-')
}

fn digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

fn invalid_path() -> Problem {
    problem(
        "workspace_invalid_path",
        "Use a relative workspace path without parent traversal or symlinks.",
    )
}

fn conflict() -> Problem {
    problem(
        "workspace_conflict",
        "The file changed. Read it again before editing.",
    )
}

fn io_error(error: io::Error) -> Problem {
    let code = match error.kind() {
        io::ErrorKind::NotFound => "workspace_not_found",
        io::ErrorKind::PermissionDenied => "workspace_access_denied",
        _ => "workspace_io_error",
    };
    Problem {
        code: code.into(),
        message: error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("workspace-test-{}", Uuid::new_v4()));
            fs::create_dir_all(path.join("workspace")).unwrap();
            Self(path)
        }

        fn root(&self) -> PathBuf {
            self.0.join("workspace")
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn workspace_reads_lists_and_compares_content_before_an_atomic_edit() {
        let fixture = TestDir::new();
        let root = fixture.root();
        fs::create_dir(root.join("src")).unwrap();
        fs::write(root.join("src/value.txt"), "old value\n").unwrap();

        let workspace = Workspace::open(&root).unwrap();
        let tree = workspace.tree(".", 2).unwrap();
        let src = &tree["entries"][0];
        assert_eq!(src["name"], "src");
        assert_eq!(src["children"][0]["name"], "value.txt");
        let read = workspace.read("src/value.txt").unwrap();
        assert_eq!(read["text"], "old value\n");
        let expected = read["sha256"].as_str();

        assert_eq!(
            workspace
                .write("src/value.txt", "bad value", None)
                .unwrap_err()
                .code,
            "workspace_conflict"
        );
        workspace
            .write("src/value.txt", "new value\n", expected)
            .unwrap();
        assert_eq!(
            fs::read_to_string(root.join("src/value.txt")).unwrap(),
            "new value\n"
        );
        assert_eq!(
            workspace
                .write("src/value.txt", "stale value", expected)
                .unwrap_err()
                .code,
            "workspace_conflict"
        );
        workspace.write("src/created.txt", "created", None).unwrap();
        assert_eq!(
            fs::read_to_string(root.join("src/created.txt")).unwrap(),
            "created"
        );
        assert_eq!(fs::read_dir(root.join("src")).unwrap().count(), 2);

        fs::write(root.join("src/binary"), [0xff]).unwrap();
        assert_eq!(
            workspace.read("src/binary").unwrap_err().code,
            "workspace_invalid_encoding"
        );
        #[cfg(unix)]
        {
            let outside = fixture.0.join("outside.txt");
            fs::write(&outside, "outside fixture").unwrap();
            fs::hard_link(&outside, root.join("linked.txt")).unwrap();
            assert_eq!(
                workspace.read("linked.txt").unwrap_err().code,
                "workspace_invalid_path"
            );
        }
    }

    #[test]
    fn instructions_are_ordered_and_skill_discovery_leaves_the_body_for_activation() {
        let fixture = TestDir::new();
        let root = fixture.root();
        let skill = root.join(".agents/skills/check-value");
        fs::create_dir_all(&skill).unwrap();
        fs::create_dir_all(root.join("src/example")).unwrap();
        fs::write(root.join("AGENTS.md"), "root instructions").unwrap();
        fs::write(root.join("src/AGENTS.md"), "nearest instructions").unwrap();
        fs::write(
            skill.join("SKILL.md"),
            "---\nname: check-value\ndescription: Check a fixture.\n---\nPrivate body.\n",
        )
        .unwrap();
        let workspace = Workspace::open(&root).unwrap();

        let instructions = workspace.instructions("src/example/new.txt").unwrap();
        assert_eq!(instructions["entries"][0]["path"], "AGENTS.md");
        assert_eq!(instructions["entries"][1]["path"], "src/AGENTS.md");
        assert_eq!(instructions["entries"][1]["text"], "nearest instructions");
        let skills = workspace.skills().unwrap();
        assert_eq!(skills["skills"][0]["name"], "check-value");
        assert!(!skills.to_string().contains("Private body."));
        assert_eq!(
            workspace.activate("check-value").unwrap()["instructions"],
            "Private body.\n"
        );
    }

    #[test]
    fn rejects_absolute_paths_and_parent_traversal() {
        let fixture = TestDir::new();
        let workspace = Workspace::open(&fixture.root()).unwrap();
        for path in [
            "/outside.txt",
            "../outside.txt",
            "src/../../outside.txt",
            "C:\\outside.txt",
        ] {
            assert_eq!(
                workspace.read(path).unwrap_err().code,
                "workspace_invalid_path"
            );
            assert_eq!(
                workspace.write(path, "bad", None).unwrap_err().code,
                "workspace_invalid_path"
            );
            assert_eq!(
                workspace.instructions(path).unwrap_err().code,
                "workspace_invalid_path"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_cannot_open_or_replace_files_outside_the_workspace() {
        let fixture = TestDir::new();
        let root = fixture.root();
        let outside = fixture.0.join("outside.txt");
        fs::write(&outside, "outside").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link.txt")).unwrap();
        std::os::unix::fs::symlink(&fixture.0, root.join("linked-dir")).unwrap();
        let workspace = Workspace::open(&root).unwrap();

        assert!(workspace.read("link.txt").is_err());
        assert!(workspace.write("link.txt", "bad", None).is_err());
        assert!(workspace.read("linked-dir/outside.txt").is_err());
        assert!(workspace.tree("linked-dir", 2).is_err());
        assert!(workspace.instructions("linked-dir/outside.txt").is_err());
        assert_eq!(fs::read_to_string(outside).unwrap(), "outside");
    }
}
