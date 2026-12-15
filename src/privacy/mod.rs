use std::collections::HashSet;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

/// Default password-manager and credential applications excluded from clipboard capture.
pub const DEFAULT_EXCLUDED_APPS: [&str; 5] = [
    "1Password",
    "Bitwarden",
    "KeePassXC",
    "Keychain Access",
    "Passwords",
];

/// Returns the default excluded application list.
pub fn default_excluded_apps() -> Vec<String> {
    DEFAULT_EXCLUDED_APPS
        .iter()
        .map(|s| (*s).to_owned())
        .collect()
}

/// Synchronous gate invoked inside OS clipboard-change handlers before persisting or syncing.
///
/// Runs OS concealed-format checks first, then checks the focused application against
/// `excluded_apps`.
pub fn should_ignore_clipboard_event(excluded_apps: &HashSet<String>) -> bool {
    if has_concealed_format() {
        return true;
    }
    if excluded_apps.is_empty() {
        return false;
    }
    let identifiers = focused_app_identifiers();
    let refs: Vec<&str> = identifiers.iter().map(String::as_str).collect();
    is_app_excluded(&refs, excluded_apps)
}

pub(crate) fn is_app_excluded(candidates: &[&str], excluded_apps: &HashSet<String>) -> bool {
    if candidates.is_empty() || excluded_apps.is_empty() {
        return false;
    }
    for excluded in excluded_apps {
        let needle = excluded.trim();
        if needle.is_empty() {
            continue;
        }
        let needle_no_exe = strip_exe_suffix(needle);
        for candidate in candidates {
            let cand = candidate.trim();
            if cand.is_empty() {
                continue;
            }
            if cand.eq_ignore_ascii_case(needle)
                || strip_exe_suffix(cand).eq_ignore_ascii_case(needle_no_exe)
            {
                return true;
            }
        }
    }
    false
}

fn strip_exe_suffix(value: &str) -> &str {
    if value.len() > 4 && value[value.len() - 4..].eq_ignore_ascii_case(".exe") {
        &value[..value.len() - 4]
    } else {
        value
    }
}

fn has_concealed_format() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::has_concealed_format()
    }
    #[cfg(target_os = "windows")]
    {
        windows::has_concealed_format()
    }
    #[cfg(target_os = "linux")]
    {
        linux::has_concealed_format()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        false
    }
}

fn focused_app_identifiers() -> Vec<String> {
    #[cfg(target_os = "macos")]
    {
        macos::focused_app_identifiers()
    }
    #[cfg(target_os = "windows")]
    {
        windows::focused_app_identifiers()
    }
    #[cfg(target_os = "linux")]
    {
        linux::focused_app_identifiers()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_exclusions_include_expected_password_managers() {
        let defaults = default_excluded_apps();
        assert_eq!(
            defaults,
            vec![
                "1Password",
                "Bitwarden",
                "KeePassXC",
                "Keychain Access",
                "Passwords",
            ]
        );
    }

    #[test]
    fn app_exclusion_matches_case_insensitively_and_strips_exe_suffix() {
        let excluded: HashSet<String> = default_excluded_apps().into_iter().collect();
        assert!(is_app_excluded(&["1Password"], &excluded));
        assert!(is_app_excluded(&["1password.exe"], &excluded));
        assert!(is_app_excluded(
            &["com.apple.Passwords", "Passwords"],
            &excluded
        ));
        assert!(is_app_excluded(&["keepassxc"], &excluded));
        assert!(!is_app_excluded(
            &["com.apple.TextEdit", "TextEdit"],
            &excluded
        ));
        assert!(!is_app_excluded(&[], &excluded));
    }
}
