const LINUX_CONCEALED_MIME: &str = "x-kde-passwordManagerHint";

pub(crate) fn has_concealed_mime_target(targets: &[&str]) -> bool {
    targets
        .iter()
        .any(|target| target.trim().eq_ignore_ascii_case(LINUX_CONCEALED_MIME))
}

pub(super) fn has_concealed_format() -> bool {
    // Fail open when no Linux clipboard backend is active in this build.
    let _ = has_concealed_mime_target(&[]);
    false
}

pub(super) fn focused_app_identifiers() -> Vec<String> {
    // Fail open when X11 WM_CLASS or Wayland app_id is unavailable.
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_mime_target_detects_kde_password_manager_hint() {
        assert!(has_concealed_mime_target(&[
            "text/plain",
            "x-kde-passwordManagerHint"
        ]));
        assert!(!has_concealed_mime_target(&["text/plain", "text/html"]));
    }
}
