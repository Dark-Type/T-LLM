use adlamrub_client::ApiError;
use adlamrub_contracts::ClientFile;
use tauri::{AppHandle, State};
use uuid::Uuid;

use super::Connection;

#[tauri::command]
pub(super) fn local_file_supported() -> bool {
    cfg!(desktop)
}

#[tauri::command]
pub(super) async fn save_local_file(
    app: AppHandle,
    state: State<'_, Connection>,
    run: Uuid,
    approval: Uuid,
    reviewed: ClientFile,
) -> Result<(), ApiError> {
    #[cfg(desktop)]
    {
        desktop::save(app, state.api()?, run, approval, reviewed).await
    }
    #[cfg(not(desktop))]
    {
        let _ = (app, state, run, approval, reviewed);
        Err(ApiError::new(
            "Open this chat in the desktop app to save the file.",
            false,
        ))
    }
}

#[cfg(desktop)]
mod desktop {
    use std::{
        io::{self, Write},
        path::{Component, Path, PathBuf},
        time::{SystemTime, UNIX_EPOCH},
    };

    use adlamrub_client::Api;
    use adlamrub_contracts::{ClientFileOutcome, ClientFileReport};
    use cap_std::{
        ambient_authority,
        fs::{Dir, OpenOptions},
    };
    use tauri::Manager;

    use super::*;

    pub(super) async fn save(
        app: AppHandle,
        api: Api,
        run: Uuid,
        approval: Uuid,
        reviewed: ClientFile,
    ) -> Result<(), ApiError> {
        let folder = resolve_folder(&app, &reviewed)?;
        let claim = api.claim_client_file(run, approval).await?;
        if claim.file != reviewed || !claim.file.valid() {
            return Err(ApiError::new(
                "The proposed file changed. Request a new review.",
                false,
            ));
        }
        let file = claim.file;
        let expires = claim.expires_at_ms;
        let outcome = tauri::async_runtime::spawn_blocking(move || {
            if elapsed(expires) {
                return ClientFileOutcome::Unavailable;
            }
            match create_file(&folder, &file) {
                Ok(()) => ClientFileOutcome::Saved,
                Err(error) => match error.kind() {
                    io::ErrorKind::AlreadyExists => ClientFileOutcome::AlreadyExists,
                    io::ErrorKind::PermissionDenied => ClientFileOutcome::PermissionDenied,
                    _ => ClientFileOutcome::Unavailable,
                },
            }
        })
        .await
        .unwrap_or(ClientFileOutcome::Unavailable);
        let report = ClientFileReport {
            lease: claim.lease,
            outcome,
        };
        if api
            .report_client_file(run, approval, &report)
            .await
            .is_err()
            && api
                .report_client_file(run, approval, &report)
                .await
                .is_err()
        {
            return Err(ApiError::new(
                if outcome == ClientFileOutcome::Saved {
                    "The file was saved locally. The server did not receive confirmation."
                } else {
                    "The file was not saved and the server did not receive the result."
                },
                false,
            ));
        }
        Ok(())
    }

    fn elapsed(expires: i64) -> bool {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(true, |clock| {
                expires <= 0 || clock.as_millis() >= expires as u128
            })
    }

    fn resolve_folder(app: &AppHandle, file: &ClientFile) -> Result<PathBuf, ApiError> {
        let invalid = || ApiError::new("Use an exact local folder and a valid file name.", false);
        if !file.valid() {
            return Err(invalid());
        }
        #[cfg(windows)]
        {
            let stem = file
                .name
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
                .is_some_and(|suffix| {
                    matches!(
                        suffix,
                        "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    )
                })
            {
                return Err(invalid());
            }
        }
        let folder = if file.folder == "~" {
            app.path().home_dir().map_err(|_| invalid())?
        } else if file.folder == "~/Desktop" {
            app.path().desktop_dir().map_err(|_| invalid())?
        } else if let Some(rest) = file.folder.strip_prefix("~/") {
            let rest = Path::new(rest);
            if rest.has_root()
                || rest
                    .components()
                    .any(|part| matches!(part, Component::Prefix(_)))
            {
                return Err(invalid());
            }
            app.path().home_dir().map_err(|_| invalid())?.join(rest)
        } else {
            PathBuf::from(&file.folder)
        };
        if !folder.is_absolute()
            || folder.parent().is_none()
            || folder
                .components()
                .any(|part| matches!(part, Component::ParentDir))
        {
            return Err(invalid());
        }
        Ok(folder)
    }

    fn open_folder(path: &Path) -> io::Result<Dir> {
        let mut root = path;
        while let Some(parent) = root.parent() {
            root = parent;
        }
        let relative = path.strip_prefix(root).map_err(io::Error::other)?;
        let mut dir = Dir::open_ambient_dir(root, ambient_authority())?;
        for part in relative {
            #[cfg(unix)]
            {
                use rustix::fs::{Mode, OFlags, openat};
                let fd = openat(
                    &dir,
                    part,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )?;
                dir = Dir::from_std_file(fd.into());
            }
            #[cfg(not(unix))]
            {
                if dir.symlink_metadata(part)?.is_symlink() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "The folder redirects to another location.",
                    ));
                }
                dir = dir.open_dir(part)?;
            }
        }
        Ok(dir)
    }

    fn create_file(folder: &Path, file: &ClientFile) -> io::Result<()> {
        let dir = open_folder(folder)?;
        let temp = format!(".adlamrub-save-{}", Uuid::new_v4());
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut draft = dir.open_with(&temp, &options)?;
        let staged = draft
            .write_all(file.text.as_bytes())
            .and_then(|_| draft.sync_all());
        drop(draft);
        let result = staged.and_then(|_| dir.hard_link(&temp, &dir, &file.name));
        let _ = dir.remove_file(temp);
        result
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn creates_one_new_file_without_overwriting_it() {
            let folder = std::env::temp_dir()
                .canonicalize()
                .unwrap()
                .join(Uuid::new_v4().to_string());
            std::fs::create_dir(&folder).unwrap();
            let mut file = ClientFile {
                folder: folder.display().to_string(),
                name: "demo.txt".into(),
                text: "original".into(),
            };
            create_file(&folder, &file).unwrap();
            file.text = "replacement".into();
            assert_eq!(
                create_file(&folder, &file).unwrap_err().kind(),
                io::ErrorKind::AlreadyExists
            );
            assert_eq!(
                std::fs::read_to_string(folder.join("demo.txt")).unwrap(),
                "original"
            );
            std::fs::remove_dir_all(folder).unwrap();
        }

        #[cfg(unix)]
        #[test]
        fn refuses_a_folder_link() {
            let root = std::env::temp_dir()
                .canonicalize()
                .unwrap()
                .join(Uuid::new_v4().to_string());
            std::fs::create_dir(&root).unwrap();
            let actual = root.join("actual");
            std::fs::create_dir(&actual).unwrap();
            let link = root.join("link");
            std::os::unix::fs::symlink(&actual, &link).unwrap();
            assert!(open_folder(&link).is_err());
            std::fs::remove_dir_all(root).unwrap();
        }
    }
}
