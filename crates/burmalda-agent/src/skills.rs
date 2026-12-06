use std::{
    io::{self, BufRead, BufReader, Read},
    path::Path,
};

use burmalda_contracts::Problem;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    agent::{ToolSpec, problem},
    workspace::{Workspace, access_error, portable_component},
};

const ROOT: &str = ".agents/skills";
pub(crate) const ACTIVATE: &str = "workspace_skill_activate";
const FRONTMATTER_BYTES: usize = 8 * 1024;
const CATALOG_BYTES: usize = 12 * 1024;
const BODY_BYTES: usize = 12 * 1024;
const MAX_ENTRIES: usize = 128;

#[derive(Deserialize, Serialize)]
struct Metadata {
    name: String,
    description: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ActivateArgs {
    name: String,
}

pub(crate) fn spec() -> ToolSpec {
    ToolSpec {
        name: ACTIVATE.into(),
        description: "Load the full instructions for a relevant skill from the workspace skill catalog. The returned directory is the base for its relative file references.".into(),
        parameters: json!({"type":"object","properties":{
            "name":{"type":"string","description":"Exact skill name from the workspace skill catalog."}
        },"required":["name"],"additionalProperties":false}),
    }
}

impl Workspace {
    pub(crate) fn skill_root(&self, name: &str) -> Result<cap_std::fs::Dir, Problem> {
        self.open_skill(name)?;
        self.root
            .open_dir(Path::new(ROOT).join(name))
            .map_err(access_error)
    }

    pub(crate) async fn skill_catalog(&self) -> Result<Value, Problem> {
        let workspace = self.clone();
        tokio::task::spawn_blocking(move || workspace.discover_skills())
            .await
            .unwrap_or_else(|_| Err(problem("internal", "Skill discovery failed.")))
    }

    fn discover_skills(&self) -> Result<Value, Problem> {
        let entries = match self.root.read_dir(ROOT) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(json!({"skills": [], "truncated": false}));
            }
            Err(error) => return Err(access_error(error)),
        };
        let mut skills = Vec::new();
        let mut truncated = false;
        for (index, entry) in entries.enumerate() {
            if index == MAX_ENTRIES {
                truncated = true;
                break;
            }
            let entry = entry.map_err(access_error)?;
            if !entry.file_type().map_err(access_error)?.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str().filter(|name| valid_name(name)) else {
                continue;
            };
            if let Ok((metadata, _)) = self.open_skill(name) {
                skills.push(metadata);
            }
        }
        skills.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        let mut bytes = 0;
        let mut catalog = Vec::new();
        for skill in skills {
            let value = json!(skill);
            bytes += value.to_string().len() + 1;
            if bytes > CATALOG_BYTES {
                truncated = true;
                break;
            }
            catalog.push(value);
        }
        Ok(json!({"skills": catalog, "truncated": truncated}))
    }

    pub(crate) fn activate_skill(&self, args: ActivateArgs) -> Result<Value, Problem> {
        let (metadata, reader) = self.open_skill(&args.name)?;
        let mut body = Vec::new();
        reader
            .take((BODY_BYTES + 1) as u64)
            .read_to_end(&mut body)
            .map_err(access_error)?;
        if body.len() > BODY_BYTES {
            return Err(body_limit());
        }
        let body = String::from_utf8(body).map_err(|_| invalid_skill())?;
        if body.contains('\0') {
            return Err(invalid_skill());
        }
        let result = json!({
            "name": metadata.name,
            "directory": format!("{ROOT}/{}", args.name),
            "instructions": body,
        });
        if result.to_string().len() > BODY_BYTES {
            return Err(body_limit());
        }
        Ok(result)
    }

    fn open_skill(&self, name: &str) -> Result<(Metadata, BufReader<cap_std::fs::File>), Problem> {
        if !valid_name(name) {
            return Err(problem(
                "workspace_invalid_skill_name",
                "Provide a valid skill name.",
            ));
        }
        let directory = Path::new(ROOT).join(name);
        let path = directory.join("SKILL.md");
        if !self
            .root
            .symlink_metadata(&directory)
            .map_err(access_error)?
            .is_dir()
            || !self
                .root
                .symlink_metadata(&path)
                .map_err(access_error)?
                .is_file()
        {
            return Err(invalid_skill());
        }
        let (file, _) = self.open_file(&path, false)?;
        let mut reader = BufReader::new(file);
        let metadata = read_frontmatter((&mut reader).take((FRONTMATTER_BYTES + 1) as u64), name)?;
        Ok((metadata, reader))
    }
}

fn read_frontmatter(mut reader: impl BufRead, name: &str) -> Result<Metadata, Problem> {
    let mut line = String::new();
    let mut consumed = reader.read_line(&mut line).map_err(|_| invalid_skill())?;
    if line
        .trim_start_matches('\u{feff}')
        .trim_end_matches(['\r', '\n'])
        != "---"
    {
        return Err(invalid_skill());
    }
    let mut yaml = String::new();
    loop {
        line.clear();
        let read = reader.read_line(&mut line).map_err(|_| invalid_skill())?;
        consumed += read;
        if read == 0 || consumed > FRONTMATTER_BYTES {
            return Err(invalid_skill());
        }
        if line.trim_end_matches(['\r', '\n']) == "---" {
            break;
        }
        yaml.push_str(&line);
    }
    let metadata: Metadata = yaml_serde::from_str(&yaml).map_err(|_| invalid_skill())?;
    if metadata.name != name
        || metadata.description.trim().is_empty()
        || metadata.description.chars().count() > 1024
        || metadata.description.contains('\0')
    {
        return Err(invalid_skill());
    }
    Ok(metadata)
}

fn valid_name(name: &str) -> bool {
    portable_component(name)
        && name.chars().count() <= 64
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
        && name
            .chars()
            .all(|ch| ch == '-' || ch.is_alphabetic() && ch.is_lowercase() || ch.is_numeric())
}

fn invalid_skill() -> Problem {
    problem(
        "workspace_invalid_skill",
        "The skill must have valid UTF-8 content and YAML frontmatter with a matching name and a description.",
    )
}

fn body_limit() -> Problem {
    problem(
        "workspace_skill_limit",
        "Skill instructions exceed the 12 KiB result limit. Move detailed material to referenced files.",
    )
}
