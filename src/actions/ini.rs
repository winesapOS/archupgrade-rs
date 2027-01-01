use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use crate::cli::IniAction;
use crate::error::AppError;
use crate::spec::schema::{IniEditAction, IniEnsureSection, IniKeyRef, IniOp, IniRenameSection, IniSetKey};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IniDocument {
    lines: Vec<String>,
}

impl IniDocument {
    #[must_use]
    pub fn parse(content: &str) -> Self {
        let lines = content.lines().map(|l| l.trim_end_matches('\r').to_owned()).collect();
        Self { lines }
    }

    pub fn load(path: &Path, create_if_missing: bool) -> Result<Self, AppError> {
        match fs::read_to_string(path) {
            Ok(text) => Ok(Self::parse(&text)),
            Err(err) if err.kind() == ErrorKind::NotFound && create_if_missing => Ok(Self { lines: Vec::new() }),
            Err(err) => Err(AppError::io(path, err)),
        }
    }

    #[must_use]
    pub fn render(&self) -> String {
        if self.lines.is_empty() {
            return String::new();
        }
        let mut out = self.lines.join("\n");
        out.push('\n');
        out
    }

    pub fn save_atomic(&self, path: &Path) -> Result<(), AppError> {
        write_file_atomic(path, self.render().as_bytes())
    }

    #[must_use]
    pub fn get_key(&self, section: &str, key: &str) -> Option<String> {
        let (start, end) = self.section_body_range(section)?;
        for line in &self.lines[start..end] {
            if let Some((k, v)) = parse_key_value_line(line) {
                if k == key {
                    return Some(v.unwrap_or("").to_owned());
                }
            }
        }
        None
    }

    #[must_use]
    pub fn list_keys(&self, section: &str) -> Option<Vec<String>> {
        let (start, end) = self.section_body_range(section)?;
        let mut keys = Vec::new();
        for line in &self.lines[start..end] {
            if let Some((k, _)) = parse_key_value_line(line) {
                keys.push(k.to_owned());
            }
        }
        Some(keys)
    }

    #[must_use]
    pub fn list_sections(&self) -> Vec<String> {
        self.lines
            .iter()
            .filter_map(|line| parse_section_header(line).map(ToOwned::to_owned))
            .collect()
    }

    pub fn apply_ops(&mut self, ops: &[IniOp]) {
        for op in ops {
            match op {
                IniOp::SetKey(IniSetKey {
                    section,
                    key,
                    value,
                    no_spaces,
                }) => self.set_key(section, key, Some(value.as_str()), *no_spaces),
                IniOp::EnableFlag(IniKeyRef { section, key }) => self.enable_flag(section, key),
                IniOp::DisableFlag(IniKeyRef { section, key }) => self.delete_key(section, key),
                IniOp::DeleteKey(IniKeyRef { section, key }) => self.delete_key(section, key),
                IniOp::DeleteSection(section) => self.delete_section(section),
                IniOp::RenameSection(IniRenameSection { from, to }) => self.rename_section(from, to),
                IniOp::EnsureSection(IniEnsureSection { section, before, after }) => {
                    self.ensure_section(section, before.as_deref(), after.as_deref());
                }
            }
        }
    }

    pub fn set_key(&mut self, section: &str, key: &str, value: Option<&str>, no_spaces: bool) {
        let formatted = format_kv_line(key, value, no_spaces);
        if let Some((start, end)) = self.section_body_range(section) {
            for line in &mut self.lines[start..end] {
                if let Some((k, _)) = parse_key_value_line(line) {
                    if k == key {
                        *line = formatted;
                        return;
                    }
                }
            }
            let insert_at = last_content_line_in_range(&self.lines, start, end);
            self.lines.insert(insert_at, formatted);
            return;
        }

        if !section.is_empty() {
            self.ensure_section(section, None, None);
            if let Some((start, end)) = self.section_body_range(section) {
                let insert_at = last_content_line_in_range(&self.lines, start, end);
                self.lines.insert(insert_at, formatted);
            }
        }
    }

    pub fn enable_flag(&mut self, section: &str, key: &str) {
        if !section.is_empty() {
            self.ensure_section(section, None, None);
        }
        let Some((start, end)) = self.section_body_range(section) else {
            return;
        };

        for line in &mut self.lines[start..end] {
            if let Some((k, _)) = parse_key_value_line(line) {
                if k == key {
                    *line = key.to_owned();
                    return;
                }
            }
            if is_commented_flag(line, key) {
                *line = key.to_owned();
                return;
            }
        }

        let insert_at = last_content_line_in_range(&self.lines, start, end);
        self.lines.insert(insert_at, key.to_owned());
    }

    pub fn delete_key(&mut self, section: &str, key: &str) {
        let ranges = self.section_body_ranges(section);
        for (start, end) in ranges.into_iter().rev() {
            let mut idx = end;
            while idx > start {
                idx -= 1;
                if let Some((k, _)) = parse_key_value_line(&self.lines[idx]) {
                    if k == key {
                        self.lines.remove(idx);
                    }
                }
            }
        }
    }

    pub fn delete_section(&mut self, section: &str) {
        if section.is_empty() {
            return;
        }
        while let Some((header_idx, end_idx)) = self.section_full_range(section) {
            self.lines.drain(header_idx..end_idx);
        }
        trim_leading_and_double_blanks(&mut self.lines);
    }

    pub fn rename_section(&mut self, from: &str, to: &str) {
        if from.is_empty() || to.is_empty() {
            return;
        }
        for line in &mut self.lines {
            if parse_section_header(line) == Some(from) {
                *line = format!("[{to}]");
            }
        }
    }

    pub fn ensure_section(&mut self, section: &str, before: Option<&str>, after: Option<&str>) {
        if section.is_empty() || self.section_full_range(section).is_some() {
            return;
        }

        if let Some(target) = before {
            if let Some((target_header, _)) = self.section_full_range(target) {
                self.lines.insert(target_header, String::new());
                self.lines.insert(target_header, format!("[{section}]"));
                return;
            }
        }

        if let Some(target) = after {
            if let Some((_, target_end)) = self.section_full_range(target) {
                let mut pos = target_end;
                if pos > 0 && !self.lines[pos - 1].trim().is_empty() {
                    self.lines.insert(pos, String::new());
                    pos += 1;
                }
                self.lines.insert(pos, format!("[{section}]"));
                if pos + 1 < self.lines.len() && !self.lines[pos + 1].trim().is_empty() {
                    self.lines.insert(pos + 1, String::new());
                }
                return;
            }
        }

        if !self.lines.is_empty() && !self.lines.last().is_some_and(|l| l.trim().is_empty()) {
            self.lines.push(String::new());
        }
        self.lines.push(format!("[{section}]"));
    }

    fn section_full_range(&self, section: &str) -> Option<(usize, usize)> {
        let header_idx = self
            .lines
            .iter()
            .position(|line| parse_section_header(line) == Some(section))?;
        let end_idx = self.lines[header_idx + 1..]
            .iter()
            .position(|line| parse_section_header(line).is_some())
            .map_or(self.lines.len(), |rel| header_idx + 1 + rel);
        Some((header_idx, end_idx))
    }

    fn section_body_range(&self, section: &str) -> Option<(usize, usize)> {
        if section.is_empty() {
            let end_idx = self
                .lines
                .iter()
                .position(|line| parse_section_header(line).is_some())
                .unwrap_or(self.lines.len());
            return Some((0, end_idx));
        }
        let (header_idx, end_idx) = self.section_full_range(section)?;
        Some((header_idx + 1, end_idx))
    }

    fn section_body_ranges(&self, section: &str) -> Vec<(usize, usize)> {
        if section.is_empty() {
            return self.section_body_range(section).into_iter().collect();
        }
        let mut ranges = Vec::new();
        let mut pos = 0;
        while pos < self.lines.len() {
            if parse_section_header(&self.lines[pos]) == Some(section) {
                let end_idx = self.lines[pos + 1..]
                    .iter()
                    .position(|line| parse_section_header(line).is_some())
                    .map_or(self.lines.len(), |rel| pos + 1 + rel);
                ranges.push((pos + 1, end_idx));
                pos = end_idx;
            } else {
                pos += 1;
            }
        }
        ranges
    }
}

pub fn execute_ini_edit(root: &Path, action: &IniEditAction) -> Result<(), AppError> {
    let path = crate::conditions::resolve_rooted_path(root, &action.path);
    let mut doc = IniDocument::load(&path, true)?;
    doc.apply_ops(&action.ops);
    doc.save_atomic(&path)
}

pub fn run_ini_cli(action: &IniAction) -> Result<(), AppError> {
    match action {
        IniAction::Get { file, section, key } => {
            let doc = IniDocument::load(file, false)?;
            match key.as_deref() {
                Some(k) => match doc.get_key(section, k) {
                    Some(val) => {
                        println!("{val}");
                        Ok(())
                    }
                    None => Err(AppError::Cli(format!(
                        "key '{k}' not found in section '{section}' of '{}'",
                        file.display()
                    ))),
                },
                None if section.is_empty() => {
                    for sec in doc.list_sections() {
                        println!("{sec}");
                    }
                    Ok(())
                }
                None => match doc.list_keys(section) {
                    Some(keys) => {
                        for k in keys {
                            println!("{k}");
                        }
                        Ok(())
                    }
                    None => Err(AppError::Cli(format!(
                        "section '{section}' not found in '{}'",
                        file.display()
                    ))),
                },
            }
        }
        IniAction::Set {
            file,
            section,
            key,
            value,
            no_spaces,
            create,
        } => {
            let mut doc = IniDocument::load(file, *create)?;
            doc.set_key(section, key, value.as_deref(), *no_spaces);
            doc.save_atomic(file)
        }
        IniAction::Del { file, section, key } => {
            let mut doc = IniDocument::load(file, false)?;
            match key.as_deref() {
                Some(k) => doc.delete_key(section, k),
                None => doc.delete_section(section),
            }
            doc.save_atomic(file)
        }
        IniAction::RenameSection {
            file,
            old_section,
            new_section,
        } => {
            let mut doc = IniDocument::load(file, false)?;
            doc.rename_section(old_section, new_section);
            doc.save_atomic(file)
        }
        IniAction::EnsureSection {
            file,
            section,
            before,
            after,
        } => {
            let mut doc = IniDocument::load(file, true)?;
            doc.ensure_section(section, before.as_deref(), after.as_deref());
            doc.save_atomic(file)
        }
    }
}

pub(crate) fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), AppError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|err| AppError::io(parent, err))?;
        }
    }

    let existing_perms = fs::metadata(path).ok().map(|m| m.permissions());
    let tmp_path = temp_sibling_path(path);

    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&tmp_path)
        .map_err(|err| AppError::io(&tmp_path, err))?;

    file.write_all(bytes).map_err(|err| AppError::io(&tmp_path, err))?;
    file.sync_all().map_err(|err| AppError::io(&tmp_path, err))?;
    drop(file);

    if let Some(perms) = existing_perms {
        let _ = fs::set_permissions(&tmp_path, perms);
    }

    fs::rename(&tmp_path, path).map_err(|err| AppError::io(path, err))?;
    Ok(())
}

fn temp_sibling_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(format!(".archupgrade.tmp.{}", std::process::id()));
    PathBuf::from(os)
}

fn parse_section_header(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    if trimmed.starts_with('[') && trimmed.ends_with(']') && trimmed.len() >= 2 {
        Some(trimmed[1..trimmed.len() - 1].trim())
    } else {
        None
    }
}

fn parse_key_value_line(line: &str) -> Option<(&str, Option<&str>)> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') || trimmed.starts_with('[') {
        return None;
    }
    if let Some((k, v)) = trimmed.split_once('=') {
        let key = k.trim();
        if key.is_empty() {
            return None;
        }
        Some((key, Some(v.trim())))
    } else if !trimmed.contains(char::is_whitespace) {
        Some((trimmed, None))
    } else {
        None
    }
}

fn is_commented_flag(line: &str, key: &str) -> bool {
    let trimmed = line.trim();
    let Some(rest) = trimmed.strip_prefix('#') else {
        return false;
    };
    rest.trim() == key
}

fn format_kv_line(key: &str, value: Option<&str>, no_spaces: bool) -> String {
    match value {
        Some(v) if no_spaces => format!("{key}={v}"),
        Some(v) => format!("{key} = {v}"),
        None => key.to_owned(),
    }
}

fn last_content_line_in_range(lines: &[String], start: usize, end: usize) -> usize {
    let mut pos = end;
    while pos > start && lines[pos - 1].trim().is_empty() {
        pos -= 1;
    }
    pos
}

fn trim_leading_and_double_blanks(lines: &mut Vec<String>) {
    while lines.first().is_some_and(|l| l.trim().is_empty()) {
        lines.remove(0);
    }
    let mut prev_blank = false;
    lines.retain(|line| {
        let blank = line.trim().is_empty();
        let keep = !(blank && prev_blank);
        prev_blank = blank;
        keep
    });
}
