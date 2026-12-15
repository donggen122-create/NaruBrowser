//! A private staging directory for one approved native browser download.
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Debug, PartialEq, Eq)]
pub struct DownloadFile {
    root: PathBuf,
    staging: PathBuf,
    id: String,
    pub name: String,
}

fn invalid() -> io::Error {
    io::Error::other("The private download location is unavailable.")
}

fn directory(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || path.canonicalize()? != path {
        return Err(invalid());
    }
    Ok(())
}

fn safe_name(name: &str) -> String {
    let leaf = name.rsplit(['/', '\\']).next().unwrap_or("");
    let name: String = leaf
        .chars()
        .take(80)
        .map(|c| {
            if c.is_control() || "<>:\"|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let name = name.trim_matches(['.', ' ']);
    if name.is_empty() {
        "download".into()
    } else {
        name.into()
    }
}

impl DownloadFile {
    pub(super) fn prepare(session_dir: &Path, suggested: &str) -> io::Result<Self> {
        let root = session_dir.canonicalize()?;
        let tmp = root.join("tmp");
        directory(&tmp)?;
        directory(&root.join("artifacts"))?;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let staging = tmp.join(format!("download-{id}"));
        fs::create_dir(&staging)?;
        Ok(Self {
            root,
            staging,
            id,
            name: safe_name(suggested),
        })
    }

    pub fn path(&self) -> PathBuf {
        self.staging.join("transfer")
    }

    /// Chromium expects an ordinary absolute Windows path in the native download callback.
    pub fn cef_path(&self) -> PathBuf {
        crate::agent_rt::paths::without_verbatim(&self.path())
    }

    /// CEF supplies the completed item's actual path. A changed path or
    /// redirected staging directory cannot authorize access to another file.
    pub(super) fn finish(&self, actual: &Path) -> io::Result<String> {
        let source = self.path();
        directory(&self.staging)?;
        if actual.canonicalize()? != source || !fs::symlink_metadata(&source)?.is_file() {
            return Err(invalid());
        }
        let artifacts = self.root.join("artifacts");
        directory(&artifacts)?;
        let name = format!("download-{}-{}", self.id, self.name);
        let destination = artifacts.join(&name);
        // Publish only a complete file, without replacing an existing artifact.
        crate::ai_workspace::move_new(&source, &destination)?;
        Ok(format!("artifacts/{name}"))
    }
}

impl Drop for DownloadFile {
    fn drop(&mut self) {
        if directory(&self.staging).is_err() {
            return;
        }
        // Chromium can assign temporary names before it settles on transfer.
        // Only regular files directly inside our exclusive directory belong to us.
        if let Ok(entries) = fs::read_dir(&self.staging) {
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|kind| kind.is_file()) {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
        let _ = fs::remove_dir(&self.staging);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::test_support::TestDir;

    #[test]
    fn stages_privately_and_keeps_duplicate_names_distinct() {
        let temp = TestDir::new();
        for dir in ["artifacts", "tmp"] {
            fs::create_dir(temp.path().join(dir)).unwrap();
        }
        let mut relative = Vec::new();
        for bytes in ["a", "b"] {
            let file = DownloadFile::prepare(temp.path(), "../outside/file?.txt").unwrap();
            assert_eq!(file.name, "file_.txt");
            let path = file.path();
            fs::write(&path, bytes).unwrap();
            let result = file.finish(&path).unwrap();
            assert_eq!(
                fs::read_to_string(temp.path().join(&result)).unwrap(),
                bytes
            );
            relative.push(result);
        }
        assert_ne!(relative[0], relative[1]);
        let pending = DownloadFile::prepare(temp.path(), "x").unwrap();
        fs::write(pending.path().with_extension("crdownload"), "partial").unwrap();
        drop(pending);
        assert_eq!(fs::read_dir(temp.path().join("tmp")).unwrap().count(), 0);
    }
}
