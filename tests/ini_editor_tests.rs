use archupgrade::actions::ini::IniDocument;
use archupgrade::spec::schema::{IniEnsureSection, IniKeyRef, IniOp, IniRenameSection, IniSetKey};

#[test]
fn edits_pacman_conf_preserving_comments_and_positioning_sections() {
    let pacman_conf = "\
# Pacman configuration
[options]
HoldPkg = pacman glibc
#Color
SyncFirst = pacman
SigLevel = Required DatabaseOptional

[core]
Server = https://old.mirror/$repo/os/$arch
Include = /etc/pacman.d/mirrorlist

[extra]
Include = /etc/pacman.d/mirrorlist

[community]
Include = /etc/pacman.d/mirrorlist

[holo]
Server = https://steamdeck/$repo/os/$arch
";

    let mut doc = IniDocument::parse(pacman_conf);
    doc.apply_ops(&[
        IniOp::DeleteKey(IniKeyRef {
            section: "options".into(),
            key: "SyncFirst".into(),
        }),
        IniOp::EnableFlag(IniKeyRef {
            section: "options".into(),
            key: "Color".into(),
        }),
        IniOp::DeleteKey(IniKeyRef {
            section: "core".into(),
            key: "Server".into(),
        }),
        IniOp::DeleteSection("community".into()),
        IniOp::RenameSection(IniRenameSection {
            from: "holo".into(),
            to: "holo-rel".into(),
        }),
        IniOp::EnsureSection(IniEnsureSection {
            section: "winesapos-rolling".into(),
            before: Some("core".into()),
            after: None,
        }),
        IniOp::SetKey(IniSetKey {
            section: "winesapos-rolling".into(),
            key: "Server".into(),
            value: "https://winesapos.lukeshort.cloud/repo/$repo/$arch".into(),
            no_spaces: false,
        }),
    ]);

    let rendered = doc.render();
    assert!(rendered.contains("# Pacman configuration"));
    assert!(!rendered.contains("SyncFirst"));
    assert!(rendered.contains("\nColor\n"));
    assert!(!rendered.contains("[community]"));
    assert!(rendered.contains("[holo-rel]"));
    assert!(!rendered.contains("[holo]\n"));
    assert_eq!(doc.get_key("core", "Server"), None);
    assert_eq!(
        doc.get_key("core", "Include").as_deref(),
        Some("/etc/pacman.d/mirrorlist")
    );

    let pos_winesap = rendered.find("[winesapos-rolling]").expect("winesapos-rolling added");
    let pos_core = rendered.find("[core]").expect("core present");
    assert!(
        pos_winesap < pos_core,
        "winesapos-rolling must precede core:\n{rendered}"
    );
}

#[test]
fn edits_sectionless_grub_config_without_spaces() {
    let grub = "\
# GRUB config
GRUB_DEFAULT=saved
GRUB_TIMEOUT=5
";
    let mut doc = IniDocument::parse(grub);
    doc.apply_ops(&[
        IniOp::SetKey(IniSetKey {
            section: String::new(),
            key: "GRUB_THEME".into(),
            value: "/boot/grub/themes/Vimix/theme.txt".into(),
            no_spaces: true,
        }),
        IniOp::SetKey(IniSetKey {
            section: String::new(),
            key: "GRUB_TIMEOUT".into(),
            value: "3".into(),
            no_spaces: true,
        }),
    ]);

    let rendered = doc.render();
    assert!(rendered.contains("# GRUB config"));
    assert!(rendered.contains("GRUB_TIMEOUT=3"));
    assert!(rendered.contains("GRUB_THEME=/boot/grub/themes/Vimix/theme.txt"));
    assert_eq!(doc.get_key("", "GRUB_TIMEOUT").as_deref(), Some("3"));
}

#[test]
fn delete_key_removes_entries_from_duplicate_sections() {
    let pacman_conf = "\
# First options block
[options]
HoldPkg = pacman glibc
XferCommand = /usr/bin/curl-static -o %o %u

[core]
Include = /etc/pacman.d/mirrorlist

# Second options block
[options]
NoExtract = usr/share/doc/*
XferCommand = /usr/bin/curl-static -L -o %o %u
";
    let mut doc = IniDocument::parse(pacman_conf);
    doc.apply_ops(&[IniOp::DeleteKey(IniKeyRef {
        section: "options".into(),
        key: "XferCommand".into(),
    })]);

    let rendered = doc.render();
    assert!(!rendered.contains("XferCommand"));
    assert!(rendered.contains("HoldPkg = pacman glibc"));
    assert!(rendered.contains("NoExtract = usr/share/doc/*"));
    assert!(rendered.contains("# First options block"));
    assert!(rendered.contains("# Second options block"));
}
