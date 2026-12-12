use std::collections::BTreeMap;
use std::fmt;

use serde::de::{self, Deserializer, MapAccess, Visitor};
use serde::{Deserialize, Serialize};

pub const SUPPORTED_SPEC_MAJOR: u64 = 1;

const fn default_true() -> bool {
    true
}

const fn default_connect_timeout() -> u64 {
    15
}

const fn default_retries() -> u32 {
    3
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RawSpec {
    pub version: String,
    #[serde(default)]
    pub vars: BTreeMap<String, String>,
    #[serde(default)]
    pub includes: Vec<IncludeEntry>,
    #[serde(default)]
    pub self_update: Option<SelfUpdateSpec>,
    #[serde(default)]
    pub preflight: Option<PreflightSpec>,
    #[serde(default)]
    pub upgrade: Option<UpgradeSpec>,
    #[serde(default)]
    pub finalize: Option<FinalizeSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum IncludeEntry {
    Local(String),
    Remote(RemoteInclude),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteInclude {
    pub url: String,
    #[serde(default)]
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SelfUpdateSpec {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub manifest_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PreflightSpec {
    #[serde(default = "default_true")]
    pub require_root: bool,
    #[serde(default, alias = "required-space")]
    pub required_space: Option<String>,
    #[serde(default)]
    pub connectivity: Option<ConnectivitySpec>,
    #[serde(default)]
    pub tools: Option<ToolsSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectivitySpec {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub expected_body: Option<String>,
    #[serde(default = "default_connect_timeout")]
    pub timeout_secs: u64,
    #[serde(default = "default_retries")]
    pub retries: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ToolsSpec {
    #[serde(default)]
    pub pacman_static: Option<PacmanStaticToolSpec>,
    #[serde(default)]
    pub aur: Option<AurToolSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PacmanStaticToolSpec {
    #[serde(default = "default_true")]
    pub prefer: bool,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub min_version: Option<String>,
    #[serde(default)]
    pub bootstrap: Option<ArchiveSource>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AurToolSpec {
    #[serde(default)]
    pub prefer: Vec<String>,
    #[serde(default)]
    pub user: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveSource {
    pub url: String,
    pub hash: String,
    #[serde(rename = "hash-algorithm", alias = "hash_algorithm")]
    pub hash_algorithm: HashAlgorithm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HashAlgorithm {
    Sha256,
    Sha512,
    Blake3,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UpgradeSpec {
    #[serde(default, alias = "required-space")]
    pub required_space: Option<String>,
    #[serde(default)]
    pub phases: Vec<PhaseSpec>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    #[serde(alias = "libalpm")]
    Pacman,
    Archive,
    Aur,
    Flatpak,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PhaseSpec {
    pub name: String,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub when: Option<Condition>,
    #[serde(default)]
    pub backend: Option<Backend>,
    #[serde(default)]
    pub preinstall: Vec<HookStep>,
    #[serde(default)]
    pub packages: Vec<PackageEntry>,
    #[serde(default)]
    pub actions: Vec<ActionEntry>,
    #[serde(default)]
    pub postinstall: Vec<HookStep>,
    #[serde(default)]
    pub reboot: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum HookStep {
    Shell(String),
    Action(Box<ActionEntry>),
}

impl<'de> Deserialize<'de> for HookStep {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct HookStepVisitor;

        impl<'de> Visitor<'de> for HookStepVisitor {
            type Value = HookStep;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a shell command string or an action mapping")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(HookStep::Shell(value.to_owned()))
            }

            fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(HookStep::Shell(value))
            }

            fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let entry = deserialize_action_map(map)?;
                Ok(HookStep::Action(Box::new(entry)))
            }
        }

        deserializer.deserialize_any(HookStepVisitor)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum PackageEntry {
    Name(String),
    Archive(ArchivePackage),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ArchivePackage {
    pub name: String,
    pub url: String,
    pub hash: String,
    #[serde(rename = "hash-algorithm", alias = "hash_algorithm")]
    pub hash_algorithm: HashAlgorithm,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum StringOrList {
    Single(String),
    List(Vec<String>),
}

impl StringOrList {
    #[must_use]
    pub fn as_slice(&self) -> &[String] {
        match self {
            Self::Single(s) => std::slice::from_ref(s),
            Self::List(list) => list.as_slice(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum PackageMatcher {
    Exact(String),
    Regex(RegexPattern),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RegexPattern {
    pub regex: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub enum VersionOp {
    #[serde(rename = "==")]
    Eq,
    #[serde(rename = "!=")]
    Neq,
    #[serde(rename = "<")]
    Lt,
    #[serde(rename = "<=")]
    Lte,
    #[serde(rename = ">")]
    Gt,
    #[serde(rename = ">=")]
    Gte,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PackageVersionCheck {
    pub name: String,
    pub op: VersionOp,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FileContainsCheck {
    pub path: String,
    pub pattern: String,
    #[serde(default)]
    pub regex: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VarCheck {
    pub name: String,
    #[serde(default)]
    pub eq: Option<String>,
    #[serde(default)]
    pub neq: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Condition {
    Distro(StringOrList),
    DistroLike(StringOrList),
    PackageInstalled(PackageMatcher),
    PackageNotInstalled(PackageMatcher),
    PackageVersion(PackageVersionCheck),
    FileExists(String),
    FileNotExists(String),
    FileContains(FileContainsCheck),
    FileNotContains(FileContainsCheck),
    CommandExists(String),
    ServiceEnabled(String),
    ServiceActive(String),
    Flag(String),
    Var(VarCheck),
    CommandSucceeds(String),
    All(Vec<Condition>),
    Any(Vec<Condition>),
    Not(Box<Condition>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ActionEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<Condition>,
    #[serde(flatten)]
    pub action: ActionKind,
}

impl<'de> Deserialize<'de> for ActionEntry {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct ActionEntryVisitor;

        impl<'de> Visitor<'de> for ActionEntryVisitor {
            type Value = ActionEntry;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an action mapping with one action key and optional 'when'")
            }

            fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                deserialize_action_map(map)
            }
        }

        deserializer.deserialize_map(ActionEntryVisitor)
    }
}

fn deserialize_action_map<'de, A>(mut map: A) -> Result<ActionEntry, A::Error>
where
    A: MapAccess<'de>,
{
    let mut when: Option<Condition> = None;
    let mut action: Option<ActionKind> = None;

    while let Some(key) = map.next_key::<String>()? {
        if key == "when" {
            if when.is_some() {
                return Err(de::Error::duplicate_field("when"));
            }
            when = Some(map.next_value()?);
            continue;
        }
        if action.is_some() {
            return Err(de::Error::custom(format!(
                "action item must define only one action, found extra key '{key}'"
            )));
        }
        let parsed = match key.as_str() {
            "package_install" => ActionKind::PackageInstall(map.next_value()?),
            "package_remove" => ActionKind::PackageRemove(map.next_value()?),
            "package_replace" => ActionKind::PackageReplace(map.next_value()?),
            "system_upgrade" => ActionKind::SystemUpgrade(map.next_value()?),
            "remove_orphans" => ActionKind::RemoveOrphans(map.next_value()?),
            "pacman_repair" => ActionKind::PacmanRepair(map.next_value()?),
            "refresh_mirrors" => ActionKind::RefreshMirrors(map.next_value()?),
            "keyring_refresh" => ActionKind::KeyringRefresh(map.next_value()?),
            "fix_pacman_permissions" => ActionKind::FixPacmanPermissions(map.next_value()?),
            "aur_upgrade" => ActionKind::AurUpgrade(map.next_value()?),
            "flatpak_upgrade" => ActionKind::FlatpakUpgrade(map.next_value()?),
            "ini_edit" => ActionKind::IniEdit(map.next_value()?),
            "text_edit" => ActionKind::TextEdit(map.next_value()?),
            "file_write" => ActionKind::FileWrite(map.next_value()?),
            "file_remove" => ActionKind::FileRemove(map.next_value()?),
            "file_download" => ActionKind::FileDownload(map.next_value()?),
            "symlink" => ActionKind::Symlink(map.next_value()?),
            "copy" => ActionKind::Copy(map.next_value()?),
            "systemd" => ActionKind::Systemd(map.next_value()?),
            "set_flag" => ActionKind::SetFlag(map.next_value()?),
            "shell" => ActionKind::Shell(map.next_value()?),
            other => {
                return Err(de::Error::unknown_field(
                    other,
                    &[
                        "when",
                        "package_install",
                        "package_remove",
                        "package_replace",
                        "system_upgrade",
                        "remove_orphans",
                        "pacman_repair",
                        "refresh_mirrors",
                        "keyring_refresh",
                        "fix_pacman_permissions",
                        "aur_upgrade",
                        "flatpak_upgrade",
                        "ini_edit",
                        "text_edit",
                        "file_write",
                        "file_remove",
                        "file_download",
                        "symlink",
                        "copy",
                        "systemd",
                        "set_flag",
                        "shell",
                    ],
                ));
            }
        };
        action = Some(parsed);
    }

    let action = action.ok_or_else(|| de::Error::custom("action item is missing an action key"))?;
    Ok(ActionEntry { when, action })
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    PackageInstall(PackageInstallAction),
    PackageRemove(PackageRemoveAction),
    PackageReplace(PackageReplaceAction),
    SystemUpgrade(SystemUpgradeAction),
    RemoveOrphans(ToggleAction),
    PacmanRepair(PacmanRepairAction),
    RefreshMirrors(RefreshMirrorsAction),
    KeyringRefresh(KeyringRefreshAction),
    FixPacmanPermissions(ToggleAction),
    AurUpgrade(AurUpgradeAction),
    FlatpakUpgrade(FlatpakUpgradeAction),
    IniEdit(IniEditAction),
    TextEdit(TextEditAction),
    FileWrite(FileWriteEntry),
    FileRemove(Vec<String>),
    FileDownload(FileDownloadAction),
    Symlink(SymlinkAction),
    Copy(CopyAction),
    Systemd(SystemdAction),
    SetFlag(String),
    Shell(ShellAction),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PackageInstallAction {
    #[serde(default = "default_pacman_backend")]
    pub backend: Backend,
    pub packages: Vec<String>,
    #[serde(default = "default_true")]
    pub needed: bool,
    #[serde(default)]
    pub ask_replace: bool,
    #[serde(default)]
    pub overwrite_glob: Option<String>,
}

const fn default_pacman_backend() -> Backend {
    Backend::Pacman
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PackageRemoveAction {
    pub packages: Vec<String>,
    #[serde(default)]
    pub recursive: bool,
    #[serde(default = "default_true")]
    pub nosave: bool,
    #[serde(default)]
    pub nodeps: u8,
    #[serde(default = "default_true")]
    pub ignore_missing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PackageReplaceAction {
    pub remove: Vec<String>,
    #[serde(default)]
    pub remove_nodeps: u8,
    #[serde(default = "default_true")]
    pub remove_nosave: bool,
    #[serde(default = "default_pacman_backend")]
    pub install_backend: Backend,
    pub install: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SystemUpgradeAction {
    #[serde(default = "default_true")]
    pub sync_dbs: bool,
    #[serde(default = "default_true")]
    pub ask_replace: bool,
    #[serde(default)]
    pub retry_with_mirror_refresh: bool,
    #[serde(default)]
    pub retry_overwrite_glob: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ToggleAction {
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PacmanRepairAction {
    #[serde(default = "default_true")]
    pub only_if_corrupt: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RefreshMirrorsAction {
    #[serde(default)]
    pub only_on_sync_failure: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct KeyringRefreshAction {
    #[serde(default)]
    pub reinit_gnupg: bool,
    #[serde(default)]
    pub recv_keys: Vec<String>,
    #[serde(default)]
    pub lsign_keys: Vec<String>,
    #[serde(default)]
    pub populate: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AurUpgradeAction {
    #[serde(default)]
    pub retry_overwrite_glob: Option<String>,
    #[serde(default)]
    pub user: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FlatpakUpgradeAction {
    #[serde(default = "default_true")]
    pub system: bool,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default = "default_true")]
    pub repair: bool,
    #[serde(default = "default_true")]
    pub uninstall_unused: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct IniEditAction {
    pub path: String,
    pub ops: Vec<IniOp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IniOp {
    SetKey(IniSetKey),
    EnableFlag(IniKeyRef),
    DisableFlag(IniKeyRef),
    DeleteKey(IniKeyRef),
    DeleteSection(String),
    RenameSection(IniRenameSection),
    EnsureSection(IniEnsureSection),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct IniSetKey {
    pub section: String,
    pub key: String,
    pub value: String,
    #[serde(default)]
    pub no_spaces: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct IniKeyRef {
    pub section: String,
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct IniRenameSection {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct IniEnsureSection {
    pub section: String,
    #[serde(default)]
    pub before: Option<String>,
    #[serde(default)]
    pub after: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TextEditOp {
    EnsureLine,
    RemoveLines,
    ReplaceRegex,
    WriteIfNotMatching,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TextEditAction {
    pub path: String,
    pub op: TextEditOp,
    #[serde(default)]
    pub pattern: Option<String>,
    #[serde(default)]
    pub line: Option<String>,
    #[serde(default)]
    pub replacement: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub regex: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FileWriteEntry {
    pub path: String,
    pub content: String,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub owner: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FileDownloadAction {
    pub url: String,
    pub path: String,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub sha512: Option<String>,
    #[serde(default)]
    pub blake3: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SymlinkAction {
    pub target: String,
    pub link: String,
    #[serde(default = "default_true")]
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CopyAction {
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub owner: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemdOp {
    Start,
    Stop,
    Restart,
    Enable,
    Disable,
    EnableNow,
    DisableNow,
    Mask,
    Unmask,
    StopAndMask,
    DaemonReload,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SystemdAction {
    pub action: SystemdOp,
    #[serde(default)]
    pub units: Vec<String>,
    #[serde(default)]
    pub ignore_missing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum ShellAction {
    Simple(String),
    Detailed(DetailedShellAction),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DetailedShellAction {
    pub command: String,
    #[serde(default)]
    pub as_user: Option<String>,
    #[serde(default)]
    pub ignore_errors: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FinalizeSpec {
    #[serde(default)]
    pub shell: Vec<String>,
    #[serde(default)]
    pub file_write: Vec<FileWriteEntry>,
    #[serde(default)]
    pub file_remove: Vec<String>,
    #[serde(default, alias = "clean-caches")]
    pub clean_caches: bool,
    #[serde(default = "default_true")]
    pub sync: bool,
    #[serde(default)]
    pub verify: Option<VerifySpec>,
    #[serde(default)]
    pub reboot: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VerifySpec {
    #[serde(default)]
    pub pacman_up_to_date: bool,
    #[serde(default)]
    pub aur_up_to_date: bool,
    #[serde(default)]
    pub connectivity: bool,
    #[serde(default)]
    pub assertions: Vec<Condition>,
}
