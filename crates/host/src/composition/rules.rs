use super::*;
use gatekit_session::{hold_route, publication::write_json, validate_private_handle};
use semver::{Version, VersionReq};
use std::{
    fs::File,
    io::{self, Read},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

const POLICY_VERSION: u32 = 1;
const MAX_BYTES: usize = 1 << 20;

impl Revision {
    pub(super) fn valid(&self) -> bool {
        self.version.len() <= 128
            && Version::parse(&self.version).is_ok()
            && self.sha256.len() == 64
            && self.sha256.bytes().all(|c| c.is_ascii_hexdigit())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Choice {
    Baseline,
    Prefer(String),
    Order(Vec<String>),
}

impl Choice {
    pub(super) fn applicable(&self, policy: &Policy, participants: &BTreeSet<&str>) -> bool {
        match self {
            Self::Baseline => !matches!(policy, Policy::Cancellable),
            Self::Prefer(id) => {
                matches!(policy, Policy::Exclusive | Policy::Membership { .. })
                    && participants.contains(id.as_str())
            }
            Self::Order(ids) => {
                *policy == Policy::Ordered
                    && ids.len() == participants.len()
                    && ids.iter().map(String::as_str).collect::<BTreeSet<_>>() == *participants
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RuleStatus {
    Eligible,
    DifferentGeneration,
    DifferentParticipants,
    DifferentRevision,
    DifferentPolicy,
    InvalidChoice,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preference {
    pub selector: Selector,
    pub participants: BTreeMap<String, Revision>,
    pub policy_version: u32,
    pub choice: Choice,
}

impl Preference {
    /// Keep generation and policy changes visible as stale preferences for
    /// the same field, without leaking choices to another member of a set.
    fn concerns(&self, selector: &Selector) -> bool {
        let saved = &self.selector;
        saved.operation.operation == selector.operation.operation
            && saved.side == selector.side
            && saved.property == selector.property
            && saved.slot == selector.slot
            && saved.scene == selector.scene
            && saved.view == selector.view
            && match (&saved.policy, &selector.policy) {
                (Policy::Membership { member: a }, Policy::Membership { member: b }) => a == b,
                (Policy::Membership { .. }, _) | (_, Policy::Membership { .. }) => false,
                _ => true,
            }
    }

    pub(super) fn status(&self, inputs: &Inputs, ids: &BTreeSet<&str>) -> RuleStatus {
        let selector = &inputs.target.selector;
        if self.selector.operation != selector.operation {
            RuleStatus::DifferentGeneration
        } else if self.policy_version != POLICY_VERSION || &self.selector != selector {
            RuleStatus::DifferentPolicy
        } else if !self
            .participants
            .keys()
            .map(String::as_str)
            .eq(ids.iter().copied())
        {
            RuleStatus::DifferentParticipants
        } else if self.participants.iter().any(|(id, revision)| {
            !revision.valid() || inputs.contributions[id].revision != *revision
        }) {
            RuleStatus::DifferentRevision
        } else if !self.choice.applicable(&selector.policy, ids) {
            RuleStatus::InvalidChoice
        } else {
            RuleStatus::Eligible
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Compatibility {
    pub source: String,
    pub revision: Revision,
    rule: Rule,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    operation: String,
    generation: u32,
    scene: Option<String>,
    slot: Option<String>,
    view: Option<String>,
    property: Option<String>,
    member: Option<String>,
    participants: BTreeMap<String, String>,
    prefer: Option<String>,
    order: Option<Vec<String>>,
}

impl Compatibility {
    /// A data package can declare `resolutions = "Resolutions.toml"` under
    /// `[resources]`. Call with the pin held by this package's active context.
    pub fn load(
        package: &gatekit_session::packages::Package,
        files: &mut gatekit_session::packages::Pinned,
    ) -> io::Result<Vec<Self>> {
        let manifest = &package.manifest;
        let Some(bytes) = files.resource(manifest, "resolutions", MAX_BYTES as u64)? else {
            return Ok(Vec::new());
        };
        let text = std::str::from_utf8(&bytes).map_err(io::Error::other)?;
        Self::parse(&manifest.id, package.into(), text)
    }

    /// Parse a pinned package's declarative TOML without running its entry.
    pub fn parse(source: &str, revision: Revision, text: &str) -> io::Result<Vec<Self>> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Document {
            resolution: Vec<Rule>,
        }
        if !gatekit_sdk::valid_package_id(source) || !revision.valid() || text.len() > MAX_BYTES {
            return Err(io::Error::other(
                "Invalid compatibility package or document size",
            ));
        }
        let document: Document = toml::from_str(text).map_err(io::Error::other)?;
        if !(1..=256).contains(&document.resolution.len()) {
            return Err(io::Error::other("Expected 1 to 256 resolution rules"));
        }
        document
            .resolution
            .into_iter()
            .map(|rule| {
                let candidate = Self {
                    source: source.to_owned(),
                    revision: revision.clone(),
                    rule,
                };
                let r = &candidate.rule;
                let ids = r.participants.keys().map(String::as_str).collect();
                if r.operation.is_empty()
                    || r.operation.len() > 256
                    || r.generation == 0
                    || !(2..=256).contains(&r.participants.len())
                    || r.participants.iter().any(|(id, req)| {
                        !gatekit_sdk::valid_package_id(id) || VersionReq::parse(req).is_err()
                    })
                    || !candidate.choice().is_some_and(|c| {
                        c.applicable(&Policy::Exclusive, &ids)
                            || c.applicable(&Policy::Ordered, &ids)
                    })
                {
                    return Err(io::Error::other("Invalid resolution rule"));
                }
                Ok(candidate)
            })
            .collect()
    }

    fn concerns(&self, s: &Selector) -> bool {
        let r = &self.rule;
        r.operation == s.operation.operation
            && r.scene.as_ref().is_none_or(|v| *v == s.scene)
            && r.slot.as_ref().is_none_or(|v| *v == s.slot)
            && r.view.as_ref().is_none_or(|v| *v == s.view)
            && r.property.as_ref().is_none_or(|v| *v == s.property)
            && r.member
                .as_ref()
                .is_none_or(|v| matches!(&s.policy, Policy::Membership { member } if member == v))
    }

    pub(super) fn choice(&self) -> Option<Choice> {
        match (&self.rule.prefer, &self.rule.order) {
            (Some(id), None) => Some(Choice::Prefer(id.clone())),
            (None, Some(ids)) => Some(Choice::Order(ids.clone())),
            _ => None,
        }
    }

    pub(super) fn status(&self, inputs: &Inputs, ids: &BTreeSet<&str>) -> RuleStatus {
        let selector = &inputs.target.selector;
        if !self.concerns(selector) || self.rule.generation != selector.operation.generation {
            RuleStatus::DifferentGeneration
        } else if !self
            .rule
            .participants
            .keys()
            .map(String::as_str)
            .eq(ids.iter().copied())
        {
            RuleStatus::DifferentParticipants
        } else if self.rule.participants.iter().any(|(id, req)| {
            let version = &inputs.contributions[id].revision.version;
            !VersionReq::parse(req)
                .is_ok_and(|r| Version::parse(version).is_ok_and(|v| r.matches(&v)))
        }) {
            RuleStatus::DifferentRevision
        } else if !self
            .choice()
            .is_some_and(|c| c.applicable(&selector.policy, ids))
        {
            RuleStatus::InvalidChoice
        } else {
            RuleStatus::Eligible
        }
    }
}

impl Inputs {
    pub(crate) fn select<'a>(
        &mut self,
        preferences: &Preferences,
        packages: impl IntoIterator<Item = &'a Compatibility>,
    ) {
        let selector = &self.target.selector;
        self.preference = preferences
            .entries
            .iter()
            .find(|p| p.concerns(selector))
            .cloned();
        self.compatibility = packages
            .into_iter()
            .filter(|p| p.concerns(selector))
            .cloned()
            .collect();
        self.compatibility.sort_by(|a, b| a.source.cmp(&b.source));
    }

    /// Produce a profile choice and its consequences from the recorded inputs
    /// only. A playback or preview cannot be submitted to a provider.
    pub fn preview(&self, choice: Choice) -> Result<(Preference, Decision), &'static str> {
        let ids = self.participants();
        if ids.len() < 2 || !choice.applicable(&self.target.selector.policy, &ids) {
            return Err("Choice does not cover this dispute");
        }
        let preference = Preference {
            selector: self.target.selector.clone(),
            participants: ids
                .iter()
                .map(|id| ((*id).to_owned(), self.contributions[*id].revision.clone()))
                .collect(),
            policy_version: POLICY_VERSION,
            choice,
        };
        let mut copy = self.clone();
        copy.preference = Some(preference.clone());
        Ok((preference, copy.resolve()))
    }
}

#[derive(Default, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    revision: u64,
    entries: Vec<Preference>,
}

/// Bind writes to one selected profile's verified Player state directory.
/// Keep storage off the game thread. An in-memory collection supports preview.
#[derive(Clone, Default)]
pub struct Preferences {
    entries: Vec<Preference>,
    storage: Option<Storage>,
}

#[derive(Clone)]
struct Storage {
    path: PathBuf,
    _route: std::sync::Arc<[File]>,
    revision: u64,
}

impl Preferences {
    pub fn open(state: &Path) -> io::Result<Self> {
        let route = hold_route(state)?;
        let path = state.join("effect-rules.json");
        let saved = read(&path)?;
        Ok(Self {
            entries: saved.entries,
            storage: Some(Storage {
                path,
                _route: route.into(),
                revision: saved.revision,
            }),
        })
    }

    pub fn entries(&self) -> &[Preference] {
        &self.entries
    }

    pub fn remember(&mut self, preference: Preference) {
        self.forget(&preference.selector);
        self.entries.push(preference);
    }

    pub fn forget(&mut self, selector: &Selector) {
        self.entries.retain(|p| !p.concerns(selector));
    }

    pub fn save(&mut self) -> io::Result<()> {
        let store = self
            .storage
            .as_mut()
            .ok_or_else(|| io::Error::other("No selected profile"))?;
        let lock_path = store.path.with_extension("lock");
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&lock_path)?;
        validate_private_handle(&lock, &lock_path)?;
        lock.try_lock().map_err(io::Error::other)?;
        if read(&store.path)?.revision != store.revision {
            return Err(io::Error::other(
                "Profile choices changed, reload before saving",
            ));
        }
        let saved = Saved {
            revision: store
                .revision
                .checked_add(1)
                .ok_or_else(|| io::Error::other("Revision exhausted"))?,
            entries: self.entries.clone(),
        };
        if serde_json::to_vec_pretty(&saved)?.len() > MAX_BYTES {
            return Err(io::Error::other("Profile choices exceed 1 MiB"));
        }
        write_json(&store.path, &saved)?;
        store.revision = saved.revision;
        Ok(())
    }
}

fn read(path: &Path) -> io::Result<Saved> {
    let file = match File::options()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Saved::default()),
        Err(err) => return Err(err),
    };
    validate_private_handle(&file, path)?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES {
        return Err(io::Error::other("Oversized profile choices"));
    }
    Ok(serde_json::from_slice(&bytes)?)
}
