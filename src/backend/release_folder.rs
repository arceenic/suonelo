use crate::error::{AppError, Result};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evidence {
    pub path: PathBuf,
    pub root: PathBuf,
}

#[derive(Debug)]
pub struct VerifiedFolder {
    pub path: PathBuf,
    pub evidence: Evidence,
}

#[cfg(target_os = "linux")]
type RootKey = PathBuf;
#[cfg(not(target_os = "linux"))]
type RootKey = String;

fn root_key(root: &Path) -> RootKey {
    #[cfg(target_os = "linux")]
    {
        root.to_path_buf()
    }
    #[cfg(not(target_os = "linux"))]
    {
        crate::platform::paths::case_folded_key(root)
    }
}

fn unavailable(message: &str) -> AppError {
    AppError::invalid("queue", message)
}

fn canonical_root(
    cache: &mut HashMap<PathBuf, Option<(PathBuf, RootKey)>>,
    raw_root: &Path,
) -> Option<(PathBuf, RootKey)> {
    if let Some(cached) = cache.get(raw_root) {
        return cached.clone();
    }
    let resolved = dunce::canonicalize(raw_root)
        .ok()
        .filter(|root| fs::metadata(root).is_ok_and(|meta| meta.is_dir()))
        .map(|root| {
            let key = root_key(&root);
            (root, key)
        });
    cache.insert(raw_root.to_path_buf(), resolved.clone());
    resolved
}

fn verify_file_in_root(raw_path: &Path, canonical_root: &Path) -> bool {
    let Ok(file) = dunce::canonicalize(raw_path) else {
        return false;
    };
    fs::metadata(&file).is_ok_and(|meta| meta.is_file()) && file.starts_with(canonical_root)
}

/// Selects the unique verified release folder for a queue item, short-circuiting
/// redundant file stats once a root is verified or a second distinct root is found.
pub fn select(evidence: Vec<Evidence>) -> Result<VerifiedFolder> {
    let mut cache = HashMap::new();
    let mut selected: Option<(RootKey, VerifiedFolder)> = None;
    for entry in evidence {
        let Some((root, key)) = canonical_root(&mut cache, &entry.root) else {
            continue;
        };
        if selected
            .as_ref()
            .is_some_and(|(existing_key, _)| existing_key == &key)
        {
            continue;
        }
        if !verify_file_in_root(&entry.path, &root) {
            continue;
        }
        if selected.is_some() {
            return Err(unavailable(
                "This row contains multiple saved release folders.",
            ));
        }
        selected = Some((
            key,
            VerifiedFolder {
                path: root,
                evidence: entry,
            },
        ));
    }
    selected
        .map(|(_, folder)| folder)
        .ok_or_else(|| unavailable("No verified output folder is available for this release."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn resolve(evidence: Vec<Evidence>) -> Vec<VerifiedFolder> {
        let mut cache = HashMap::new();
        let mut roots = BTreeMap::new();
        for entry in evidence {
            let Some((root, key)) = canonical_root(&mut cache, &entry.root) else {
                continue;
            };
            if roots.contains_key(&key) {
                continue;
            }
            if verify_file_in_root(&entry.path, &root) {
                roots.insert(
                    key,
                    VerifiedFolder {
                        path: root,
                        evidence: entry,
                    },
                );
            }
        }
        roots.into_values().collect()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn distinct_unix_paths_with_the_same_display_text_remain_distinct() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join(OsStr::from_bytes(b"album-\xfe"));
        let second = temp.path().join(OsStr::from_bytes(b"album-\xff"));
        assert_eq!(first.to_string_lossy(), second.to_string_lossy());
        let save_evidence = |root: PathBuf| {
            std::fs::create_dir(&root).unwrap();
            let path = root.join("track.flac");
            std::fs::write(&path, b"saved").unwrap();
            Evidence { path, root }
        };
        let first = save_evidence(first);
        let second = save_evidence(second);
        assert_eq!(
            select(vec![first.clone()]).unwrap().path,
            dunce::canonicalize(&first.root).unwrap()
        );
        assert!(select(vec![first, second]).is_err());
    }

    #[test]
    fn recorded_roots_cover_multidisc_custom_and_auxiliary_outputs() {
        let temp = tempfile::tempdir().unwrap();
        let album = temp.path().join("Custom album");
        std::fs::create_dir_all(album.join("Disc 1")).unwrap();
        std::fs::create_dir_all(album.join("Disc 2")).unwrap();
        let mut evidence = Vec::new();
        for name in [
            "Disc 1/audio.flac",
            "Disc 2/audio.flac",
            "cover.jpg",
            "booklet.pdf",
            "playlist.m3u8",
            "Disc 1/lyrics.lrc",
        ] {
            let file = album.join(name);
            std::fs::write(&file, b"saved").unwrap();
            evidence.push(Evidence {
                path: file,
                root: album.clone(),
            });
        }
        assert_eq!(
            select(evidence.clone()).unwrap().path,
            dunce::canonicalize(&album).unwrap()
        );
        assert_eq!(
            select(vec![evidence[3].clone()]).unwrap().path,
            dunce::canonicalize(&album).unwrap()
        );
        assert_eq!(
            select(vec![evidence[2].clone()]).unwrap().path,
            dunce::canonicalize(&album).unwrap()
        );
        let other = temp.path().join("Another album");
        std::fs::create_dir(&other).unwrap();
        let file = other.join("track.mp3");
        std::fs::write(&file, b"saved").unwrap();
        evidence.push(Evidence {
            path: file.clone(),
            root: other.clone(),
        });
        assert_eq!(resolve(evidence.clone()).len(), 2);
        assert_eq!(
            select(vec![evidence[6].clone()]).unwrap().path,
            dunce::canonicalize(other).unwrap()
        );
        assert!(select(evidence).is_err());
        assert!(select(vec![]).is_err());
        for (path, root) in [
            (album.join("absent"), album.clone()),
            (album.join("cover.jpg"), temp.path().join("disconnected")),
            (file, album),
        ] {
            assert!(resolve(vec![Evidence { path, root }]).is_empty());
        }
    }

    #[test]
    fn select_skips_missing_first_entry_and_picks_subsequent_valid_witness() {
        let temp = tempfile::tempdir().unwrap();
        let album = temp.path().join("Album");
        std::fs::create_dir_all(&album).unwrap();
        let present = album.join("02.flac");
        std::fs::write(&present, b"audio").unwrap();
        let chosen = select(vec![
            Evidence {
                path: album.join("01-missing.flac"),
                root: album.clone(),
            },
            Evidence {
                path: present.clone(),
                root: album.clone(),
            },
            Evidence {
                path: album.join("03-also-missing.flac"),
                root: album.clone(),
            },
        ])
        .unwrap();
        assert_eq!(chosen.evidence.path, present);
        assert_eq!(chosen.path, dunce::canonicalize(&album).unwrap());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "opens Explorer; run explicitly in an isolated native smoke session"]
    fn native_explorer_smoke() {
        use std::path::Path;
        let root =
            std::env::var_os("SUONELO_FOLDER_SMOKE").expect("set an isolated existing folder");
        crate::platform::shell::open_folder_sync(
            Path::new(&root),
            "The saved release folder is missing or inaccessible.",
            "Windows could not open the saved release folder.",
        )
        .unwrap();
    }
}
