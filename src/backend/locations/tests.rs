use super::*;

#[test]
fn bootstrap_config_round_trips_all_modes_and_replaces_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let custom_dir = dir.path().join("custom-data");
    fs::create_dir_all(&custom_dir).unwrap();

    for config in [
        BootstrapConfig::app_data(),
        BootstrapConfig::legacy_portable(),
        BootstrapConfig::custom(custom_dir.clone()).unwrap(),
    ] {
        BootstrapConfig::save(dir.path(), &config).unwrap();
        let loaded = BootstrapConfig::load(dir.path()).unwrap().unwrap();
        assert_eq!(loaded, config);
    }

    let json_text = fs::read_to_string(dir.path().join(BOOTSTRAP_FILE)).unwrap();
    assert!(json_text.contains("\"custom\""));
    let serialized_appdata = serde_json::to_string(&BootstrapConfig::app_data()).unwrap();
    assert!(serialized_appdata.contains("\"appdata\""));
    let serialized_legacy = serde_json::to_string(&BootstrapConfig::legacy_portable()).unwrap();
    assert!(serialized_legacy.contains("\"legacy_portable\""));

    let leftover_tmp: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftover_tmp.is_empty());
}

#[test]
fn rejects_relative_traversal_and_sensitive_roots_and_recovers_corrupt_json() {
    assert!(BootstrapConfig::custom(PathBuf::from("relative/data")).is_err());
    let dir = tempfile::tempdir().unwrap();
    assert!(BootstrapConfig::custom(dir.path().join("../escape")).is_err());

    #[cfg(windows)]
    {
        assert!(BootstrapConfig::custom(PathBuf::from(r"C:\")).is_err());
        assert!(BootstrapConfig::custom(PathBuf::from(r"C:\Windows\Temp")).is_err());
        assert!(BootstrapConfig::custom(PathBuf::from("C:/")).is_err());
        assert!(BootstrapConfig::custom(PathBuf::from("C:/Windows")).is_err());
        assert!(BootstrapConfig::custom(PathBuf::from("C:/Windows/Temp")).is_err());
        assert!(BootstrapConfig::custom(PathBuf::from("C:/Program Files/suonelo")).is_err());
        assert!(BootstrapConfig::custom(PathBuf::from("C:/ProgramData/suonelo")).is_err());
        assert!(BootstrapConfig::custom(PathBuf::from("//?/C:/Windows/System32")).is_err());
    }
    #[cfg(unix)]
    {
        assert!(BootstrapConfig::custom(PathBuf::from("/")).is_err());
        assert!(BootstrapConfig::custom(PathBuf::from("/etc/suonelo")).is_err());
    }

    fs::write(dir.path().join(BOOTSTRAP_FILE), b"{not valid json").unwrap();
    assert_eq!(BootstrapConfig::load(dir.path()).unwrap(), None);
    assert!(!dir.path().join(BOOTSTRAP_FILE).exists());
    assert!(dir.path().join("bootstrap.json.corrupt").exists());

    fs::write(
        dir.path().join(BOOTSTRAP_FILE),
        br#"{"mode":"custom","customPath":"relative/path"}"#,
    )
    .unwrap();
    assert_eq!(BootstrapConfig::load(dir.path()).unwrap(), None);
}

#[cfg(unix)]
#[test]
fn rejects_symlink_to_sensitive_root() {
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("etc-link");
    std::os::unix::fs::symlink("/etc", &link).unwrap();
    assert!(BootstrapConfig::custom(link).is_err());
}
