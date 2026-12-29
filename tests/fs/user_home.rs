#![cfg(feature = "fs")]

use kernal_api::NormalizedPath;

#[test]
fn user_home_matches_native_account_resolution() {
    #[allow(unknown_lints, ban_std_pathbuf)]
    let expected = dirs::home_dir().map(NormalizedPath::from);
    assert_eq!(kernal_api::platform::fs::user_home_dir(), expected);
}

#[cfg(unix)]
#[test]
fn user_home_environment_probe() {
    let Ok(mode) = std::env::var("KERNAL_USER_HOME_PROBE") else {
        return;
    };
    let home = kernal_api::platform::fs::user_home_dir().expect("test account has a home");
    if mode == "override" {
        assert_eq!(home, NormalizedPath::from("/kernel-home-probe/not-created"));
    } else {
        assert!(
            !home.as_os_str().is_empty(),
            "empty HOME must use account fallback"
        );
        assert!(home.is_absolute());
    }
}

#[cfg(unix)]
#[test]
fn user_home_handles_override_empty_and_missing_environment() {
    for mode in ["override", "empty", "missing"] {
        let mut command = std::process::Command::new(NormalizedPath::current_exe().unwrap());
        command.args(["--exact", "user_home::user_home_environment_probe"]);
        command.env("KERNAL_USER_HOME_PROBE", mode);
        match mode {
            "override" => command.env("HOME", "/kernel-home-probe/not-created"),
            "empty" => command.env("HOME", ""),
            _ => command.env_remove("HOME"),
        };
        assert!(command.status().unwrap().success(), "home mode {mode}");
    }
}

#[test]
fn user_cache_and_picture_dirs_match_dirs_semantics() {
    #[allow(unknown_lints, ban_std_pathbuf)]
    let expected_cache = dirs::cache_dir().map(NormalizedPath::from);
    #[allow(unknown_lints, ban_std_pathbuf)]
    let expected_picture = dirs::picture_dir().map(NormalizedPath::from);
    assert_eq!(kernal_api::platform::fs::user_cache_dir(), expected_cache);
    assert_eq!(
        kernal_api::platform::fs::user_picture_dir(),
        expected_picture
    );
    if let Some(cache) = kernal_api::platform::fs::user_cache_dir() {
        assert!(cache.is_absolute());
    }
}
