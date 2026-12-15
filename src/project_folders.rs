//! A profile's remembered project folders. Only an explicitly requested attachment becomes a picker ticket.
use crate::ai_workspace::{replace_file, Workspace, PROJECT_CONFLICT};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

const FILE_NAME: &str = "project-folders.json";
const MAX_BYTES: usize = 1024 * 1024;
const UNREADABLE: &str = "프로젝트 폴더 설정을 읽지 못했습니다. 기존 파일을 보존합니다.";
const MISSING: &str = "작업 폴더를 찾을 수 없습니다. 설정에서 폴더를 다시 선택하세요.";

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    revision: String,
    path: Option<PathBuf>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u32,
    projects: BTreeMap<String, Entry>,
}

#[derive(Default)]
pub(crate) struct ProjectFolders {
    entries: BTreeMap<String, Entry>,
    unreadable: bool,
}

#[derive(Serialize)]
pub(crate) struct FolderMeta {
    pub name: Option<String>,
    pub revision: String,
}

fn local_path(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err(MISSING.into());
    }
    #[cfg(windows)]
    fn check_drive(path: &Path) -> Result<(), String> {
        match path.components().next() {
            Some(std::path::Component::Prefix(p))
                if matches!(
                    p.kind(),
                    std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)
                ) =>
            {
                Ok(())
            }
            _ => Err("이 프로젝트에는 로컬 드라이브의 폴더를 선택해 주세요.".into()),
        }
    }
    #[cfg(windows)]
    check_drive(path)?;
    let real = fs::canonicalize(path).map_err(|_| MISSING)?;
    #[cfg(windows)]
    check_drive(&real)?;
    if !real.is_dir() {
        return Err(MISSING.into());
    }
    Ok(crate::agent_rt::paths::without_verbatim(&real))
}

impl ProjectFolders {
    pub fn load(profile: &Path) -> Self {
        let file = match File::open(profile.join("ai").join(FILE_NAME)) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Self::default(),
            Err(_) => {
                return Self {
                    unreadable: true,
                    ..Self::default()
                }
            }
        };
        let mut bytes = Vec::new();
        if file
            .take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .is_ok()
            && bytes.len() <= MAX_BYTES
        {
            if let Ok(Stored {
                version: 1,
                projects,
            }) = serde_json::from_slice(&bytes)
            {
                return Self {
                    entries: projects,
                    unreadable: false,
                };
            }
        }
        Self {
            unreadable: true,
            ..Self::default()
        }
    }

    pub fn meta(&self, id: &str) -> Option<FolderMeta> {
        self.entries.get(id).map(|entry| FolderMeta {
            revision: entry.revision.clone(),
            name: entry.path.as_ref().map(|p| {
                p.file_name()
                    .unwrap_or(p.as_os_str())
                    .to_string_lossy()
                    .into_owned()
            }),
        })
    }

    pub fn set(
        &mut self,
        profile: &Path,
        workspace: &Workspace,
        id: &str,
        expected: Option<&str>,
        path: Option<&Path>,
    ) -> Result<(), String> {
        if self.unreadable {
            return Err(UNREADABLE.into());
        }
        if !workspace.projects.iter().any(|p| p.id == id) {
            return Err("프로젝트를 찾지 못했습니다.".into());
        }
        let old = self.entries.get(id);
        if old.map(|e| e.revision.as_str()) != expected {
            return Err(PROJECT_CONFLICT.into());
        }
        let path = path.map(local_path).transpose()?;
        if old.and_then(|e| e.path.as_ref()) == path.as_ref() {
            return Ok(());
        }
        let mut next = self.entries.clone();
        next.retain(|key, _| workspace.projects.iter().any(|p| &p.id == key));
        next.insert(
            id.to_owned(),
            Entry {
                revision: Uuid::new_v4().to_string(),
                path,
            },
        );
        self.persist(profile, next)
    }

    pub fn forget(&mut self, profile: &Path, id: &str) -> Result<(), String> {
        if !self.entries.contains_key(id) {
            return Ok(());
        }
        let mut next = self.entries.clone();
        next.remove(id);
        self.persist(profile, next)
    }

    pub fn selected(&self, id: &str, expected: &str) -> Result<PathBuf, String> {
        if self.unreadable {
            return Err(UNREADABLE.into());
        }
        let entry = self.entries.get(id).ok_or(MISSING)?;
        if entry.revision != expected {
            return Err(PROJECT_CONFLICT.into());
        }
        let path = entry.path.as_deref().ok_or(MISSING)?;
        let real = local_path(path)?;
        if real != path {
            return Err(MISSING.into());
        }
        Ok(real)
    }

    fn persist(&mut self, profile: &Path, next: BTreeMap<String, Entry>) -> Result<(), String> {
        let stored = Stored {
            version: 1,
            projects: next,
        };
        let bytes = serde_json::to_vec(&stored).map_err(|e| e.to_string())?;
        if bytes.len() > MAX_BYTES {
            return Err("프로젝트 폴더 설정이 너무 큽니다.".into());
        }
        let dir = profile.join("ai");
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let tmp = dir.join(format!("{FILE_NAME}.tmp-{}", Uuid::new_v4()));
        let written = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .and_then(|mut f| {
                f.write_all(&bytes)?;
                f.sync_all()
            })
            .and_then(|_| replace_file(&tmp, &dir.join(FILE_NAME)));
        if let Err(e) = written {
            let _ = fs::remove_file(tmp);
            return Err(format!("프로젝트 폴더를 저장하지 못했습니다. {e}"));
        }
        self.entries = stored.projects;
        Ok(())
    }
}
