use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use regex::Regex;

use crate::actions::ini::write_file_atomic;
use crate::conditions::resolve_rooted_path;
use crate::error::AppError;
use crate::spec::schema::{TextEditAction, TextEditOp};

pub fn execute_text_edit(root: &Path, action: &TextEditAction) -> Result<bool, AppError> {
    let path = resolve_rooted_path(root, &action.path);
    let existing = match fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(err) => return Err(AppError::io(&path, err)),
    };

    if existing.is_none() && matches!(action.op, TextEditOp::RemoveLines | TextEditOp::ReplaceRegex) {
        return Ok(false);
    }

    let base = existing.as_deref().unwrap_or("");
    let Some(updated) = apply_text_edit(base, action)? else {
        return Ok(false);
    };

    write_file_atomic(&path, updated.as_bytes())?;
    Ok(true)
}

pub fn apply_text_edit(existing: &str, action: &TextEditAction) -> Result<Option<String>, AppError> {
    match action.op {
        TextEditOp::EnsureLine => apply_ensure_line(existing, action),
        TextEditOp::RemoveLines => apply_remove_lines(existing, action),
        TextEditOp::ReplaceRegex => apply_replace_regex(existing, action),
        TextEditOp::WriteIfNotMatching => apply_write_if_not_matching(existing, action),
    }
}

fn apply_ensure_line(existing: &str, action: &TextEditAction) -> Result<Option<String>, AppError> {
    let line = action
        .line
        .as_deref()
        .ok_or_else(|| AppError::SpecValidation("text_edit ensure_line requires 'line'".to_owned()))?;

    let already_present = match action.pattern.as_deref() {
        Some(pattern) if action.regex => {
            let re = compile_regex(pattern, "ensure_line")?;
            existing.lines().any(|l| re.is_match(l))
        }
        Some(pattern) => existing.lines().any(|l| l.contains(pattern)),
        None => existing.lines().any(|l| l.trim_end_matches('\r') == line),
    };

    if already_present {
        return Ok(None);
    }

    let mut out = existing.to_owned();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(line);
    out.push('\n');
    Ok(Some(out))
}

fn apply_remove_lines(existing: &str, action: &TextEditAction) -> Result<Option<String>, AppError> {
    let pattern = action
        .pattern
        .as_deref()
        .ok_or_else(|| AppError::SpecValidation("text_edit remove_lines requires 'pattern'".to_owned()))?;

    let compiled = if action.regex {
        Some(compile_regex(pattern, "remove_lines")?)
    } else {
        None
    };

    let mut kept = Vec::new();
    let mut removed_any = false;
    for line in existing.lines() {
        let matches = match &compiled {
            Some(re) => re.is_match(line),
            None => line.contains(pattern),
        };
        if matches {
            removed_any = true;
        } else {
            kept.push(line);
        }
    }

    if !removed_any {
        return Ok(None);
    }

    let mut out = kept.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    Ok(Some(out))
}

fn apply_replace_regex(existing: &str, action: &TextEditAction) -> Result<Option<String>, AppError> {
    let pattern = action
        .pattern
        .as_deref()
        .ok_or_else(|| AppError::SpecValidation("text_edit replace_regex requires 'pattern'".to_owned()))?;
    let replacement = action
        .replacement
        .as_deref()
        .ok_or_else(|| AppError::SpecValidation("text_edit replace_regex requires 'replacement'".to_owned()))?;

    let re = compile_regex(pattern, "replace_regex")?;
    let replaced = re.replace_all(existing, replacement);
    if replaced == existing {
        Ok(None)
    } else {
        Ok(Some(replaced.into_owned()))
    }
}

fn apply_write_if_not_matching(existing: &str, action: &TextEditAction) -> Result<Option<String>, AppError> {
    let pattern = action
        .pattern
        .as_deref()
        .ok_or_else(|| AppError::SpecValidation("text_edit write_if_not_matching requires 'pattern'".to_owned()))?;
    let content = action
        .content
        .as_deref()
        .ok_or_else(|| AppError::SpecValidation("text_edit write_if_not_matching requires 'content'".to_owned()))?;

    let matched = if action.regex {
        let re = compile_regex(pattern, "write_if_not_matching")?;
        existing.lines().any(|l| re.is_match(l)) || re.is_match(existing)
    } else {
        existing.contains(pattern)
    };

    if matched {
        Ok(None)
    } else {
        Ok(Some(content.to_owned()))
    }
}

fn compile_regex(pattern: &str, op: &str) -> Result<Regex, AppError> {
    Regex::new(pattern).map_err(|err| AppError::SpecValidation(format!("invalid regex in text_edit {op}: {err}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ensure_line_and_remove_lines_are_idempotent() {
        let ensure = TextEditAction {
            path: "/etc/environment".into(),
            op: TextEditOp::EnsureLine,
            pattern: Some("^MAKEFLAGS=".into()),
            line: Some("MAKEFLAGS=\"-j $(nproc)\"".into()),
            replacement: None,
            content: None,
            regex: true,
        };
        let first = apply_text_edit("EDITOR=nano\n", &ensure)
            .expect("ok")
            .expect("line appended");
        assert_eq!(first, "EDITOR=nano\nMAKEFLAGS=\"-j $(nproc)\"\n");
        assert!(apply_text_edit(&first, &ensure).expect("ok").is_none());

        let remove = TextEditAction {
            path: "/etc/environment".into(),
            op: TextEditOp::RemoveLines,
            pattern: Some("NVK_I_WANT_A_BROKEN_VULKAN_DRIVER=1".into()),
            line: None,
            replacement: None,
            content: None,
            regex: false,
        };
        let cleaned = apply_text_edit("EDITOR=nano\nNVK_I_WANT_A_BROKEN_VULKAN_DRIVER=1\n", &remove)
            .expect("ok")
            .expect("line removed");
        assert_eq!(cleaned, "EDITOR=nano\n");
        assert!(apply_text_edit(&cleaned, &remove).expect("ok").is_none());
    }

    #[test]
    fn replace_regex_and_write_if_not_matching_work() {
        let fstab_edit = TextEditAction {
            path: "/etc/fstab".into(),
            op: TextEditOp::ReplaceRegex,
            pattern: Some("ramfs".into()),
            line: None,
            replacement: Some("tmpfs".into()),
            content: None,
            regex: true,
        };
        let updated = apply_text_edit("none /tmp ramfs defaults 0 0\n", &fstab_edit)
            .expect("ok")
            .expect("replaced");
        assert_eq!(updated, "none /tmp tmpfs defaults 0 0\n");

        let gai_content = "precedence ::ffff:0:0/96  100\n";
        let gai_edit = TextEditAction {
            path: "/etc/gai.conf".into(),
            op: TextEditOp::WriteIfNotMatching,
            pattern: Some("^precedence ::ffff:0:0/96  100$".into()),
            line: None,
            replacement: None,
            content: Some(gai_content.into()),
            regex: true,
        };
        assert_eq!(
            apply_text_edit("# default\n", &gai_edit).expect("ok").as_deref(),
            Some(gai_content)
        );
        assert!(apply_text_edit(gai_content, &gai_edit).expect("ok").is_none());
    }
}
