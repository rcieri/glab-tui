//! The SSH and GPG keys of the signed-in account, and the keys on this
//! machine they are compared with.
//!
//! * Server rows come from `parse_gitlab_ssh_keys`, `parse_github_ssh_keys`,
//!   `parse_github_gpg_keys` and `parse_gitlab_gpg_entries`. GitHub's SSH
//!   authentication and signing keys are separate server objects with their
//!   own ids, so they stay separate rows (`SshKeyUsage::Auth` / `Signing`),
//!   while GitLab's one object carries all three usages.
//! * An SSH fingerprint is always computed here from the public key
//!   (`ssh_fingerprint`, the `SHA256:` form `ssh-keygen -l` prints), because
//!   neither host lists one. A GPG fingerprint is only known where `gpg`
//!   described the key (`parse_gpg_colons`): GitHub lists the 16 hex digit
//!   key id alone, which `GpgKey::matches_fingerprint` matches against the end
//!   of a full fingerprint.
//! * `ssh_local_notes` and `gpg_local_notes` compare local keys with the
//!   server by fingerprint for the muted Local line under the tables.
//! * Key material never reaches argv: adds pass a file path, and a pasted key
//!   is classified by `KeyMaterial::detect` before it is written to one.

use chrono::{DateTime, Utc};
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// What a server SSH key may be used for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SshKeyUsage {
    Auth,
    Signing,
    AuthAndSigning,
}

impl SshKeyUsage {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auth => "auth",
            Self::Signing => "sign",
            Self::AuthAndSigning => "auth+sign",
        }
    }

    fn from_gitlab(usage_type: Option<&str>) -> Self {
        match usage_type {
            Some("signing") => Self::Signing,
            Some("auth") => Self::Auth,
            _ => Self::AuthAndSigning,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshKey {
    pub id: u64,
    pub title: String,
    /// `ed25519`, `rsa-4096`, ...
    pub key_type: String,
    /// `SHA256:<base64>`, empty when the key line could not be read.
    pub fingerprint: String,
    pub usage: SshKeyUsage,
    pub expires_at: Option<DateTime<Utc>>,
    pub created_at: Option<DateTime<Utc>>,
    pub public_key: String,
}

impl SshKey {
    /// The delete target: ids of GitHub's authentication and signing keys
    /// are separate sequences.
    pub fn row_key(&self) -> (SshKeyUsage, u64) {
        (self.usage, self.id)
    }

    pub fn expiry(&self, now: DateTime<Utc>) -> KeyExpiry {
        KeyExpiry::of(self.expires_at, now)
    }
}

/// How far a key is from its expiry date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyExpiry {
    Never,
    Expired,
    /// Whole hours left.
    InHours(i64),
}

/// Keys that run out within this many days are flagged as expiring soon.
pub const EXPIRING_SOON_DAYS: i64 = 30;

const HOURS_PER_DAY: i64 = 24;

impl KeyExpiry {
    pub fn of(expires_at: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Self {
        match expires_at {
            None => Self::Never,
            Some(at) if at <= now => Self::Expired,
            Some(at) => Self::InHours((at - now).num_hours()),
        }
    }

    pub fn label(self) -> String {
        match self {
            Self::Never => "never".to_string(),
            Self::Expired => "expired".to_string(),
            Self::InHours(hours) if hours >= 2 * HOURS_PER_DAY => {
                format!("in {} days", hours / HOURS_PER_DAY)
            }
            Self::InHours(hours) if hours >= HOURS_PER_DAY => "in 1 day".to_string(),
            Self::InHours(hours) if hours >= 1 => format!("in {hours} hours"),
            Self::InHours(_) => "in <1 hour".to_string(),
        }
    }

    pub fn is_soon(self) -> bool {
        matches!(self, Self::InHours(hours) if hours < EXPIRING_SOON_DAYS * HOURS_PER_DAY)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpgKeyStatus {
    Valid,
    Expired,
    Revoked,
}

impl GpgKeyStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Valid => "valid",
            Self::Expired => "expired",
            Self::Revoked => "revoked",
        }
    }

    fn of(is_revoked: bool, expires_at: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Self {
        if is_revoked {
            Self::Revoked
        } else if expires_at.is_some_and(|at| at <= now) {
            Self::Expired
        } else {
            Self::Valid
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpgEmail {
    pub email: String,
    /// `None` where the host does not say.
    pub is_verified: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpgKey {
    /// The server's numeric id, which the delete endpoint takes.
    pub id: String,
    pub key_id: Option<String>,
    pub fingerprint: Option<String>,
    pub emails: Vec<GpgEmail>,
    pub created_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
    pub status: GpgKeyStatus,
    pub public_key: String,
}

impl GpgKey {
    /// What the Key ID column shows: the key id, else the server's own id.
    pub fn display_id(&self) -> String {
        self.key_id
            .clone()
            .unwrap_or_else(|| format!("#{}", self.id))
    }

    /// The most exact identity the server row has: the fingerprint, else the
    /// key id, else the server id, each under its own name.
    pub fn identity(&self) -> KeyIdentity {
        if let Some(fingerprint) = &self.fingerprint {
            return KeyIdentity::fingerprint(fingerprint.clone());
        }
        match &self.key_id {
            Some(key_id) => KeyIdentity {
                label: "Key ID",
                value: key_id.clone(),
            },
            None => KeyIdentity {
                label: "ID",
                value: format!("#{}", self.id),
            },
        }
    }

    /// Whether the local `fingerprint` is this key: equal to the server's
    /// fingerprint, or ending in its key id.
    pub fn matches_fingerprint(&self, fingerprint: &str) -> bool {
        let local = fingerprint.to_ascii_uppercase();
        if let Some(own) = &self.fingerprint
            && own.eq_ignore_ascii_case(&local)
        {
            return true;
        }
        self.key_id.as_deref().is_some_and(|key_id| {
            !key_id.is_empty() && local.ends_with(&key_id.to_ascii_uppercase())
        })
    }
}

/// One key as `gpg --with-colons` describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpgKeyInfo {
    pub key_id: String,
    pub fingerprint: String,
    pub emails: Vec<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
    pub status: GpgKeyStatus,
}

/// The primary keys in `gpg --with-colons` output (`pub` and `sec` records
/// with their first `fpr` and their `uid`s, subkeys left out).
pub fn parse_gpg_colons(raw: &str, now: DateTime<Utc>) -> Vec<GpgKeyInfo> {
    const VALIDITY: usize = 1;
    const KEY_ID: usize = 4;
    const CREATED: usize = 5;
    const EXPIRES: usize = 6;
    const FIELD_9: usize = 9;

    struct Pending {
        info: GpgKeyInfo,
        validity: String,
        is_primary: bool,
    }

    fn finish(pending: Pending, now: DateTime<Utc>, keys: &mut Vec<GpgKeyInfo>) {
        let status = match pending.validity.as_str() {
            "r" => GpgKeyStatus::Revoked,
            "e" => GpgKeyStatus::Expired,
            _ => GpgKeyStatus::of(false, pending.info.expires_at, now),
        };
        keys.push(GpgKeyInfo {
            status,
            ..pending.info
        });
    }

    let mut keys = Vec::new();
    let mut pending: Option<Pending> = None;
    for line in raw.lines() {
        let fields: Vec<&str> = line.split(':').collect();
        let field = |index: usize| fields.get(index).copied().unwrap_or_default();
        match field(0) {
            "pub" | "sec" => {
                if let Some(done) = pending.take() {
                    finish(done, now, &mut keys);
                }
                pending = Some(Pending {
                    info: GpgKeyInfo {
                        key_id: field(KEY_ID).to_string(),
                        fingerprint: String::new(),
                        emails: Vec::new(),
                        created_at: epoch(field(CREATED)),
                        expires_at: epoch(field(EXPIRES)),
                        status: GpgKeyStatus::Valid,
                    },
                    validity: field(VALIDITY).to_string(),
                    is_primary: true,
                });
            }
            "sub" | "ssb" => {
                if let Some(current) = pending.as_mut() {
                    current.is_primary = false;
                }
            }
            "fpr" => {
                if let Some(current) = pending.as_mut()
                    && current.is_primary
                    && current.info.fingerprint.is_empty()
                {
                    current.info.fingerprint = field(FIELD_9).to_string();
                }
            }
            "uid" => {
                if let Some(current) = pending.as_mut()
                    && current.is_primary
                    && let Some(email) = email_of(field(FIELD_9))
                    && !current.info.emails.contains(&email)
                {
                    current.info.emails.push(email);
                }
            }
            _ => {}
        }
    }
    if let Some(done) = pending {
        finish(done, now, &mut keys);
    }
    keys
}

fn timestamp(text: Option<&str>) -> Option<DateTime<Utc>> {
    crate::utils::format::parse_rfc3339(text?)
}

fn epoch(field: &str) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp(field.parse().ok()?, 0)
}

fn email_of(user_id: &str) -> Option<String> {
    let email = match user_id.rsplit_once('<') {
        Some((_, rest)) => rest.split('>').next()?,
        None => user_id,
    };
    email.contains('@').then(|| email.trim().to_string())
}

#[derive(Debug, Deserialize)]
struct GithubSshKey {
    id: u64,
    #[serde(default)]
    title: String,
    key: String,
    created_at: Option<String>,
}

/// One page of GitHub's `user/keys` (`SshKeyUsage::Auth`) or
/// `user/ssh_signing_keys` (`SshKeyUsage::Signing`) reply.
pub fn parse_github_ssh_keys(raw: &str, usage: SshKeyUsage) -> serde_json::Result<Vec<SshKey>> {
    let listed: Vec<GithubSshKey> = serde_json::from_str(raw)?;
    Ok(listed
        .into_iter()
        .map(|key| {
            ssh_key(
                key.id,
                key.title,
                &key.key,
                usage,
                None,
                timestamp(key.created_at.as_deref()),
            )
        })
        .collect())
}

#[derive(Debug, Deserialize)]
struct GitlabSshKey {
    id: u64,
    #[serde(default)]
    title: String,
    key: String,
    usage_type: Option<String>,
    expires_at: Option<String>,
    created_at: Option<String>,
}

/// GitLab's `user/keys` reply.
pub fn parse_gitlab_ssh_keys(raw: &str) -> serde_json::Result<Vec<SshKey>> {
    let listed: Vec<GitlabSshKey> = serde_json::from_str(raw)?;
    Ok(listed
        .into_iter()
        .map(|key| {
            ssh_key(
                key.id,
                key.title,
                &key.key,
                SshKeyUsage::from_gitlab(key.usage_type.as_deref()),
                timestamp(key.expires_at.as_deref()),
                timestamp(key.created_at.as_deref()),
            )
        })
        .collect())
}

fn ssh_key(
    id: u64,
    title: String,
    public_key: &str,
    usage: SshKeyUsage,
    expires_at: Option<DateTime<Utc>>,
    created_at: Option<DateTime<Utc>>,
) -> SshKey {
    let parsed = parse_ssh_public_key(public_key);
    SshKey {
        id,
        title,
        key_type: parsed
            .as_ref()
            .map(|key| key.key_type.clone())
            .unwrap_or_default(),
        fingerprint: parsed.map(|key| key.fingerprint).unwrap_or_default(),
        usage,
        expires_at,
        created_at,
        public_key: public_key.trim().to_string(),
    }
}

#[derive(Debug, Deserialize)]
struct GithubGpgKey {
    id: u64,
    key_id: String,
    #[serde(default)]
    emails: Vec<GithubGpgEmail>,
    #[serde(default)]
    revoked: bool,
    created_at: Option<String>,
    expires_at: Option<String>,
    #[serde(default)]
    raw_key: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GithubGpgEmail {
    email: String,
    #[serde(default)]
    verified: bool,
}

/// GitHub's `user/gpg_keys` reply.
pub fn parse_github_gpg_keys(raw: &str, now: DateTime<Utc>) -> serde_json::Result<Vec<GpgKey>> {
    let listed: Vec<GithubGpgKey> = serde_json::from_str(raw)?;
    Ok(listed
        .into_iter()
        .map(|key| {
            let expires_at = timestamp(key.expires_at.as_deref());
            GpgKey {
                id: key.id.to_string(),
                key_id: Some(key.key_id.to_ascii_uppercase()),
                fingerprint: None,
                emails: key
                    .emails
                    .into_iter()
                    .map(|email| GpgEmail {
                        email: email.email,
                        is_verified: Some(email.verified),
                    })
                    .collect(),
                created_at: timestamp(key.created_at.as_deref()),
                expires_at,
                status: GpgKeyStatus::of(key.revoked, expires_at, now),
                public_key: key.raw_key.unwrap_or_default(),
            }
        })
        .collect())
}

/// A GitLab GPG key as listed: its id and armored text, which `gpg` has to
/// describe because the API carries nothing else.
#[derive(Debug, Clone, Deserialize)]
pub struct GitlabGpgEntry {
    pub id: u64,
    pub key: String,
    pub created_at: Option<String>,
}

/// GitLab's `user/gpg_keys` reply.
pub fn parse_gitlab_gpg_entries(raw: &str) -> serde_json::Result<Vec<GitlabGpgEntry>> {
    serde_json::from_str(raw)
}

impl GitlabGpgEntry {
    /// The row, described by `info` when `gpg` could read the key.
    pub fn into_key(self, info: Option<GpgKeyInfo>) -> GpgKey {
        let created_at = info
            .as_ref()
            .and_then(|info| info.created_at)
            .or_else(|| timestamp(self.created_at.as_deref()));
        GpgKey {
            id: self.id.to_string(),
            key_id: info.as_ref().map(|info| info.key_id.to_ascii_uppercase()),
            fingerprint: info
                .as_ref()
                .map(|info| info.fingerprint.to_ascii_uppercase()),
            emails: info
                .as_ref()
                .map(|info| {
                    info.emails
                        .iter()
                        .map(|email| GpgEmail {
                            email: email.clone(),
                            is_verified: None,
                        })
                        .collect()
                })
                .unwrap_or_default(),
            created_at,
            expires_at: info.as_ref().and_then(|info| info.expires_at),
            status: info.map_or(GpgKeyStatus::Valid, |info| info.status),
            public_key: self.key,
        }
    }
}

/// The host and login of the signed-in account.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AccountIdentity {
    pub host: String,
    pub user: String,
}

impl AccountIdentity {
    /// From a user's `login` and the profile URL the API returns with it
    /// (`html_url` on GitHub, `web_url` on GitLab).
    pub fn from_profile(user: &str, profile_url: &str) -> Self {
        let without_scheme = profile_url
            .split_once("://")
            .map_or(profile_url, |(_, rest)| rest);
        let host = without_scheme.split('/').next().unwrap_or_default();
        Self {
            host: host.to_string(),
            user: user.to_string(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct Profile {
    #[serde(alias = "login", alias = "username")]
    user: String,
    #[serde(alias = "html_url", alias = "web_url")]
    profile_url: String,
}

/// The `user` reply of either host.
pub fn parse_account_identity(raw: &str) -> serde_json::Result<AccountIdentity> {
    let profile: Profile = serde_json::from_str(raw)?;
    Ok(AccountIdentity::from_profile(
        &profile.user,
        &profile.profile_url,
    ))
}

/// A public key line read apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshPublicKey {
    pub key_type: String,
    pub fingerprint: String,
    pub comment: String,
}

/// Reads an OpenSSH public key line (`<algorithm> <base64> [comment]`).
/// `None` unless the base64 decodes to a blob that names the same algorithm.
pub fn parse_ssh_public_key(line: &str) -> Option<SshPublicKey> {
    let mut words = line.split_whitespace();
    let algorithm = words.next()?;
    let blob = base64_decode(words.next()?)?;
    let comment = words.collect::<Vec<_>>().join(" ");
    let mut fields = SshWireFields(&blob);
    if fields.next()? != algorithm.as_bytes() {
        return None;
    }
    Some(SshPublicKey {
        key_type: key_type_label(algorithm, fields),
        fingerprint: ssh_fingerprint(&blob),
        comment,
    })
}

/// `SHA256:<unpadded base64 of the SHA-256 of the key blob>`.
pub fn ssh_fingerprint(blob: &[u8]) -> String {
    format!("SHA256:{}", base64_encode_unpadded(&Sha256::digest(blob)))
}

/// The length-prefixed strings an SSH public key blob is made of.
#[derive(Clone, Copy)]
struct SshWireFields<'a>(&'a [u8]);

impl<'a> Iterator for SshWireFields<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<&'a [u8]> {
        let (length, rest) = self.0.split_first_chunk::<4>()?;
        let length = u32::from_be_bytes(*length) as usize;
        let field = rest.get(..length)?;
        self.0 = &rest[length..];
        Some(field)
    }
}

fn key_type_label(algorithm: &str, mut fields: SshWireFields<'_>) -> String {
    match algorithm {
        "ssh-ed25519" => "ed25519".to_string(),
        "sk-ssh-ed25519@openssh.com" => "ed25519-sk".to_string(),
        "ssh-dss" => "dsa".to_string(),
        "ssh-rsa" => {
            let modulus = fields.nth(1);
            modulus.map_or_else(
                || "rsa".to_string(),
                |bytes| format!("rsa-{}", bit_length(bytes)),
            )
        }
        other => match other.strip_prefix("ecdsa-sha2-nistp") {
            Some(bits) => format!("ecdsa-{bits}"),
            None if other.starts_with("sk-ecdsa-") => "ecdsa-sk".to_string(),
            None => other.to_string(),
        },
    }
}

/// The bits of a big-endian integer, without leading zero bytes and bits.
fn bit_length(bytes: &[u8]) -> usize {
    let significant = bytes
        .iter()
        .skip_while(|byte| **byte == 0)
        .collect::<Vec<_>>();
    match significant.first() {
        None => 0,
        Some(first) => significant.len() * 8 - first.leading_zeros() as usize,
    }
}

const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

const BITS_PER_BASE64_DIGIT: u32 = 6;

fn base64_encode_unpadded(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let mut group = [0u8; 3];
        group[..chunk.len()].copy_from_slice(chunk);
        let bits = u32::from(group[0]) << 16 | u32::from(group[1]) << 8 | u32::from(group[2]);
        for digit in 0..=chunk.len() {
            let shift = 18 - digit as u32 * BITS_PER_BASE64_DIGIT;
            out.push(char::from(BASE64_ALPHABET[(bits >> shift & 0x3f) as usize]));
        }
    }
    out
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut bits = 0u32;
    let mut bit_count = 0u32;
    for byte in text.trim_end_matches('=').bytes() {
        let digit = BASE64_ALPHABET.iter().position(|&c| c == byte)? as u32;
        bits = bits << BITS_PER_BASE64_DIGIT | digit;
        bit_count += BITS_PER_BASE64_DIGIT;
        if bit_count >= 8 {
            bit_count -= 8;
            out.push((bits >> bit_count) as u8);
            bits &= (1 << bit_count) - 1;
        }
    }
    Some(out)
}

/// A local public key file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalSshKey {
    pub file_name: String,
    pub path: std::path::PathBuf,
    pub key_type: String,
    pub fingerprint: String,
    pub comment: String,
}

impl LocalSshKey {
    /// The key a `*.pub` file holds, `None` when it holds no public key line.
    pub fn from_file(path: &std::path::Path, content: &str) -> Option<Self> {
        let line = content
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())?;
        let parsed = parse_ssh_public_key(line)?;
        Some(Self {
            file_name: path.file_name()?.to_string_lossy().into_owned(),
            path: path.to_path_buf(),
            key_type: parsed.key_type,
            fingerprint: parsed.fingerprint,
            comment: parsed.comment,
        })
    }

    /// The title an add starts from: the key's comment, else the file's name.
    pub fn suggested_title(&self) -> String {
        if self.comment.is_empty() {
            self.file_name.trim_end_matches(".pub").to_string()
        } else {
            self.comment.clone()
        }
    }

    /// The server row with this key's fingerprint, whatever its usage.
    pub fn on_server<'a>(&self, server: &'a [SshKey]) -> Option<&'a SshKey> {
        server
            .iter()
            .find(|key| key.fingerprint == self.fingerprint)
    }
}

/// A key of the local GPG keyring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalGpgKey {
    pub key_id: String,
    pub fingerprint: String,
    pub emails: Vec<String>,
}

impl LocalGpgKey {
    pub fn from_info(info: GpgKeyInfo) -> Self {
        Self {
            key_id: info.key_id,
            fingerprint: info.fingerprint,
            emails: info.emails,
        }
    }

    pub fn is_on_server(&self, server: &[GpgKey]) -> bool {
        server
            .iter()
            .any(|key| key.matches_fingerprint(&self.fingerprint))
    }
}

/// One entry of the Local line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalNote {
    pub text: String,
    pub is_missing: bool,
}

/// `<file> = <server title>` for a local key the server has, `<file> missing`
/// for one it lacks.
pub fn ssh_local_notes(local: &[LocalSshKey], server: &[SshKey]) -> Vec<LocalNote> {
    local
        .iter()
        .map(|key| match key.on_server(server) {
            Some(listed) => LocalNote {
                text: format!("{} = {}", key.file_name, listed.title),
                is_missing: false,
            },
            None => LocalNote {
                text: format!("{} missing", key.file_name),
                is_missing: true,
            },
        })
        .collect()
}

/// `gpg <short fingerprint> present` or `... missing` per local GPG key.
pub fn gpg_local_notes(local: &[LocalGpgKey], server: &[GpgKey]) -> Vec<LocalNote> {
    local
        .iter()
        .map(|key| {
            let is_present = key.is_on_server(server);
            LocalNote {
                text: format!(
                    "gpg {} {}",
                    abbreviate(&key.fingerprint, GPG_FINGERPRINT_HEAD, GPG_FINGERPRINT_TAIL),
                    if is_present { "present" } else { "missing" }
                ),
                is_missing: !is_present,
            }
        })
        .collect()
}

const GPG_FINGERPRINT_HEAD: usize = 8;
const GPG_FINGERPRINT_TAIL: usize = 4;
const SSH_FINGERPRINT_HEAD: usize = 5;
const SSH_FINGERPRINT_TAIL: usize = 4;
const SSH_FINGERPRINT_PREFIX: &str = "SHA256:";

/// `3AA5C343…7BD2`: the first `head` and last `tail` characters, or the whole
/// text when cutting would not shorten it.
fn abbreviate(text: &str, head: usize, tail: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= head + tail + 1 {
        return text.to_string();
    }
    let start: String = chars[..head].iter().collect();
    let end: String = chars[chars.len() - tail..].iter().collect();
    format!("{start}…{end}")
}

/// `SHA256:Jm3kQ…9fR2`: the prefix, the first five and the last four digits.
pub fn abbreviate_ssh_fingerprint(fingerprint: &str) -> String {
    let Some(digits) = fingerprint.strip_prefix(SSH_FINGERPRINT_PREFIX) else {
        return fingerprint.to_string();
    };
    format!(
        "{SSH_FINGERPRINT_PREFIX}{}",
        abbreviate(digits, SSH_FINGERPRINT_HEAD, SSH_FINGERPRINT_TAIL)
    )
}

/// What one refresh of the Keys tab reads. A section the host failed to list
/// carries its error, so the other section still shows.
#[derive(Debug, Clone)]
pub struct AccountKeys {
    pub identity: Option<AccountIdentity>,
    pub ssh: Result<Vec<SshKey>, String>,
    pub gpg: Result<Vec<GpgKey>, String>,
    pub local_ssh: Vec<LocalSshKey>,
    pub local_gpg: Vec<LocalGpgKey>,
}

/// Where the key an add uploads comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyAddition {
    /// A public key file of `~/.ssh`.
    SshFile {
        path: std::path::PathBuf,
        title: String,
    },
    /// A key of the local GPG keyring, exported by its fingerprint.
    LocalGpg { fingerprint: String },
    /// A public key taken from the clipboard.
    Pasted {
        material: KeyMaterial,
        title: String,
    },
}

impl KeyAddition {
    /// The same addition with the title the user confirmed. A GPG key has none.
    pub fn with_title(self, new_title: &str) -> Self {
        match self {
            Self::SshFile { path, .. } => Self::SshFile {
                path,
                title: new_title.to_string(),
            },
            Self::Pasted { material, .. } => Self::Pasted {
                material,
                title: new_title.to_string(),
            },
            gpg @ Self::LocalGpg { .. } => gpg,
        }
    }

    /// What the Terminal tab's entry for the add is called.
    pub fn describe(&self) -> String {
        match self {
            Self::SshFile { title, .. } => format!("Adding SSH key {title}"),
            Self::Pasted {
                material: KeyMaterial::Ssh { .. },
                title,
            } => format!("Adding SSH key {title}"),
            Self::LocalGpg { .. }
            | Self::Pasted {
                material: KeyMaterial::Gpg { .. },
                ..
            } => "Adding GPG key".to_string(),
        }
    }
}

/// The server key a delete targets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyTarget {
    Ssh(Box<SshKey>),
    Gpg(Box<GpgKey>),
}

impl KeyTarget {
    pub fn kind_label(&self) -> &'static str {
        match self {
            Self::Ssh(_) => "SSH key",
            Self::Gpg(_) => "GPG key",
        }
    }

    pub fn name(&self) -> String {
        match self {
            Self::Ssh(key) => key.title.clone(),
            Self::Gpg(key) => key.display_id(),
        }
    }

    /// What the confirmation identifies the key by: the most exact
    /// identifier the server row has.
    pub fn identity(&self) -> KeyIdentity {
        match self {
            Self::Ssh(key) if key.fingerprint.is_empty() => {
                KeyIdentity::fingerprint("unknown".to_string())
            }
            Self::Ssh(key) => KeyIdentity::fingerprint(key.fingerprint.clone()),
            Self::Gpg(key) => key.identity(),
        }
    }

    /// The fingerprint, when the server row has one.
    pub fn fingerprint(&self) -> Option<&str> {
        match self {
            Self::Ssh(key) => Some(key.fingerprint.as_str()).filter(|f| !f.is_empty()),
            Self::Gpg(key) => key.fingerprint.as_deref(),
        }
    }
}

/// An identifier of a server key and what it is ("Fingerprint", "Key ID"),
/// so a key id is never shown as a fingerprint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyIdentity {
    pub label: &'static str,
    pub value: String,
}

impl KeyIdentity {
    fn fingerprint(value: String) -> Self {
        Self {
            label: "Fingerprint",
            value,
        }
    }
}

/// What the clipboard holds, when it is a public key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyMaterial {
    Ssh {
        public_key: SshPublicKey,
        line: String,
    },
    Gpg {
        armored: String,
    },
}

const PGP_PUBLIC_KEY_HEADER: &str = "-----BEGIN PGP PUBLIC KEY BLOCK-----";
const PGP_PUBLIC_KEY_FOOTER: &str = "-----END PGP PUBLIC KEY BLOCK-----";

impl KeyMaterial {
    /// `Err` names why the text is not a public key. A private key is
    /// refused by name, so it is never uploaded by accident, and only the
    /// key itself is kept: the first line of an SSH key, the armored block
    /// of a GPG key, never what was copied around it.
    pub fn detect(text: &str) -> Result<Self, String> {
        let text = text.trim();
        if text.contains("PRIVATE KEY") {
            return Err("the clipboard holds a private key, not a public one".to_string());
        }
        if text.starts_with(PGP_PUBLIC_KEY_HEADER) {
            let end = text
                .find(PGP_PUBLIC_KEY_FOOTER)
                .ok_or_else(|| "the clipboard holds an incomplete GPG public key".to_string())?
                + PGP_PUBLIC_KEY_FOOTER.len();
            return Ok(Self::Gpg {
                armored: format!("{}\n", &text[..end]),
            });
        }
        let line = text.lines().next().unwrap_or_default().trim();
        match parse_ssh_public_key(line) {
            Some(public_key) => Ok(Self::Ssh {
                public_key,
                line: format!("{line}\n"),
            }),
            None => Err("the clipboard holds neither an SSH nor a GPG public key".to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ED25519_LINE: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl rc@laptop";
    const ED25519_FINGERPRINT: &str = "SHA256:+DiY3wvvV6TuJJhbpZisF/zLDA0zPMSvHdkr4UvCOqU";

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-06-01T00:00:00Z")
            .unwrap()
            .to_utc()
    }

    fn at(timestamp: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(timestamp).unwrap().to_utc()
    }

    fn server_ssh(title: &str, line: &str) -> SshKey {
        let json = serde_json::json!([{ "id": 1, "title": title, "key": line }]).to_string();
        parse_gitlab_ssh_keys(&json).unwrap().remove(0)
    }

    #[test]
    fn ed25519_public_key_gets_the_fingerprint_ssh_keygen_prints() {
        let key = parse_ssh_public_key(ED25519_LINE).unwrap();

        assert_eq!(key.fingerprint, ED25519_FINGERPRINT);
        assert_eq!(key.key_type, "ed25519");
        assert_eq!(key.comment, "rc@laptop");
    }

    #[test]
    fn rsa_key_type_carries_the_modulus_bits() {
        let mut blob = Vec::new();
        let modulus = [&[0u8][..], &[0xc0; 256][..]].concat();
        for field in [&b"ssh-rsa"[..], &[0x01, 0x00, 0x01][..], &modulus[..]] {
            blob.extend((field.len() as u32).to_be_bytes());
            blob.extend(field);
        }
        let line = format!("ssh-rsa {}", base64_encode_padded(&blob));

        assert_eq!(parse_ssh_public_key(&line).unwrap().key_type, "rsa-2048");
    }

    fn base64_encode_padded(bytes: &[u8]) -> String {
        let mut text = base64_encode_unpadded(bytes);
        while !text.len().is_multiple_of(4) {
            text.push('=');
        }
        text
    }

    #[test]
    fn public_key_line_naming_another_algorithm_than_its_blob_is_rejected() {
        let line = ED25519_LINE.replace("ssh-ed25519", "ssh-rsa");

        assert_eq!(parse_ssh_public_key(&line), None);
    }

    #[test]
    fn text_that_is_not_base64_is_not_a_public_key() {
        assert_eq!(parse_ssh_public_key("ssh-ed25519 not*base64 x"), None);
        assert_eq!(parse_ssh_public_key(""), None);
    }

    #[test]
    fn ssh_fingerprint_is_abbreviated_around_its_middle() {
        assert_eq!(
            abbreviate_ssh_fingerprint(ED25519_FINGERPRINT),
            "SHA256:+DiY3…COqU"
        );
        assert_eq!(abbreviate_ssh_fingerprint("SHA256:abc"), "SHA256:abc");
    }

    #[test]
    fn gitlab_ssh_keys_carry_usage_and_expiry() {
        let json = serde_json::json!([
            {"id": 7, "title": "work-laptop", "key": ED25519_LINE,
             "usage_type": "auth_and_signing", "expires_at": "2026-06-13T00:00:00.000Z",
             "created_at": "2025-01-01T00:00:00.000Z"},
            {"id": 8, "title": "ci", "key": ED25519_LINE, "usage_type": "auth", "expires_at": null}
        ])
        .to_string();

        let keys = parse_gitlab_ssh_keys(&json).unwrap();

        assert_eq!(keys[0].usage, SshKeyUsage::AuthAndSigning);
        assert_eq!(keys[0].expiry(now()).label(), "in 12 days");
        assert_eq!(keys[0].fingerprint, ED25519_FINGERPRINT);
        assert_eq!(keys[1].usage, SshKeyUsage::Auth);
        assert_eq!(keys[1].expiry(now()), KeyExpiry::Never);
    }

    #[test]
    fn github_authentication_and_signing_keys_stay_separate_rows() {
        let listed =
            serde_json::json!([{"id": 5, "title": "home", "key": ED25519_LINE}]).to_string();

        let mut keys = parse_github_ssh_keys(&listed, SshKeyUsage::Auth).unwrap();
        keys.extend(parse_github_ssh_keys(&listed, SshKeyUsage::Signing).unwrap());

        let rows: Vec<_> = keys.iter().map(SshKey::row_key).collect();
        assert_eq!(rows, [(SshKeyUsage::Auth, 5), (SshKeyUsage::Signing, 5)]);
    }

    #[test]
    fn expiry_reads_as_never_expired_or_the_time_left() {
        let label = |expires: Option<&str>| KeyExpiry::of(expires.map(at), now()).label();

        assert_eq!(label(None), "never");
        assert_eq!(label(Some("2026-05-31T23:59:59Z")), "expired");
        assert_eq!(label(Some("2026-06-01T00:30:00Z")), "in <1 hour");
        assert_eq!(label(Some("2026-06-01T05:00:00Z")), "in 5 hours");
        assert_eq!(label(Some("2026-06-02T01:00:00Z")), "in 1 day");
        assert_eq!(label(Some("2026-06-13T12:00:00Z")), "in 12 days");
    }

    #[test]
    fn keys_expiring_within_a_month_are_flagged_soon() {
        assert!(KeyExpiry::of(Some(at("2026-06-20T00:00:00Z")), now()).is_soon());
        assert!(!KeyExpiry::of(Some(at("2026-08-20T00:00:00Z")), now()).is_soon());
        assert!(!KeyExpiry::Never.is_soon());
        assert!(!KeyExpiry::Expired.is_soon());
    }

    const GPG_COLONS: &str = "tru::1:1700000000:0:3:1:5\n\
        pub:u:255:22:3AA5C34371567BD2:1709251200:1809251200::u:::scESC::::::23::0:\n\
        fpr:::::::::AAAABBBBCCCCDDDDEEEE3AA5C34371567BD2:\n\
        uid:u::::1709251200::HASH1::Ryan C <rc@example.com>::::::::::0:\n\
        uid:u::::1709251200::HASH2::Ryan <ryan@work.example>::::::::::0:\n\
        sub:u:255:18:9999888877776666:1709251200:1809251200:::::e::::::23:\n\
        fpr:::::::::1111222233334444555566669999888877776666:\n\
        pub:e:255:22:0123456789ABCDEF:1500000000:1600000000::-:::sc::::::23::0:\n\
        fpr:::::::::0123456789ABCDEF0123456789ABCDEF01234567:\n\
        uid:e::::1500000000::HASH3::Old Key <old@example.com>::::::::::0:\n";

    #[test]
    fn gpg_colons_describe_primary_keys_without_their_subkeys() {
        let keys = parse_gpg_colons(GPG_COLONS, now());

        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0].key_id, "3AA5C34371567BD2");
        assert_eq!(keys[0].fingerprint, "AAAABBBBCCCCDDDDEEEE3AA5C34371567BD2");
        assert_eq!(keys[0].emails, ["rc@example.com", "ryan@work.example"]);
        assert_eq!(keys[0].created_at, Some(at("2024-03-01T00:00:00Z")));
        assert_eq!(keys[0].status, GpgKeyStatus::Valid);
        assert_eq!(keys[1].status, GpgKeyStatus::Expired);
    }

    #[test]
    fn revoked_gpg_key_is_revoked_even_when_it_has_not_expired() {
        let raw = "pub:r:255:22:3AA5C34371567BD2:1709251200:::-:::sc:::::::\n\
                   fpr:::::::::AAAABBBBCCCCDDDDEEEE3AA5C34371567BD2:\n";

        assert_eq!(
            parse_gpg_colons(raw, now())[0].status,
            GpgKeyStatus::Revoked
        );
    }

    #[test]
    fn github_gpg_keys_list_verified_emails_and_a_key_id() {
        let json = serde_json::json!([{
            "id": 301,
            "key_id": "3aa5c34371567bd2",
            "emails": [{"email": "rc@example.com", "verified": true}, {"email": "x@y.z", "verified": false}],
            "created_at": "2024-03-01T00:00:00Z",
            "expires_at": null,
            "revoked": false,
            "raw_key": "-----BEGIN PGP PUBLIC KEY BLOCK-----"
        }])
        .to_string();

        let keys = parse_github_gpg_keys(&json, now()).unwrap();

        assert_eq!(keys[0].id, "301");
        assert_eq!(keys[0].key_id.as_deref(), Some("3AA5C34371567BD2"));
        assert_eq!(keys[0].emails[0].is_verified, Some(true));
        assert_eq!(keys[0].emails[1].is_verified, Some(false));
        assert_eq!(keys[0].status, GpgKeyStatus::Valid);
    }

    #[test]
    fn gitlab_gpg_entry_is_described_by_gpg_when_it_could_read_the_key() {
        let raw = r#"[{"id": 4, "key": "-----BEGIN PGP PUBLIC KEY BLOCK-----", "created_at": "2025-01-01T00:00:00Z"}]"#;
        let entry = parse_gitlab_gpg_entries(raw).unwrap().remove(0);
        let info = parse_gpg_colons(GPG_COLONS, now()).remove(0);

        let described = entry.clone().into_key(Some(info));
        let bare = entry.into_key(None);

        assert_eq!(described.id, "4");
        assert_eq!(described.key_id.as_deref(), Some("3AA5C34371567BD2"));
        assert_eq!(described.created_at, Some(at("2024-03-01T00:00:00Z")));
        assert_eq!(bare.key_id, None);
        assert_eq!(bare.display_id(), "#4");
        assert_eq!(bare.created_at, Some(at("2025-01-01T00:00:00Z")));
    }

    #[test]
    fn account_identity_takes_the_host_from_the_profile_url() {
        let github = parse_account_identity(
            r#"{"login": "octocat", "html_url": "https://github.com/octocat", "id": 1}"#,
        )
        .unwrap();
        let gitlab = parse_account_identity(
            r#"{"username": "rc", "web_url": "https://gitlab.example.com/rc"}"#,
        )
        .unwrap();

        assert_eq!(
            github,
            AccountIdentity {
                host: "github.com".into(),
                user: "octocat".into()
            }
        );
        assert_eq!(
            gitlab,
            AccountIdentity {
                host: "gitlab.example.com".into(),
                user: "rc".into()
            }
        );
    }

    fn local_ssh(file: &str, line: &str) -> LocalSshKey {
        LocalSshKey::from_file(std::path::Path::new(&format!("/home/u/.ssh/{file}")), line).unwrap()
    }

    #[test]
    fn local_ssh_key_is_matched_to_the_server_row_by_fingerprint() {
        let server = [server_ssh("work-laptop", ED25519_LINE)];
        let local = [local_ssh("id_ed25519.pub", ED25519_LINE)];

        let notes = ssh_local_notes(&local, &server);

        assert_eq!(
            notes,
            [LocalNote {
                text: "id_ed25519.pub = work-laptop".into(),
                is_missing: false
            }]
        );
    }

    #[test]
    fn local_ssh_key_the_server_lacks_is_reported_missing() {
        let other = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGdZKqY0p7bq0v0o2n3wXv5mCqkJfWmW8mEJ0nQxZ1aB other";
        let server = [server_ssh("work-laptop", ED25519_LINE)];
        let local = [local_ssh("id_other.pub", other)];

        let notes = ssh_local_notes(&local, &server);

        assert_eq!(
            notes,
            [LocalNote {
                text: "id_other.pub missing".into(),
                is_missing: true
            }]
        );
    }

    #[test]
    fn local_gpg_key_is_present_when_the_server_key_id_ends_its_fingerprint() {
        let local = [LocalGpgKey {
            key_id: "3AA5C34371567BD2".into(),
            fingerprint: "AAAABBBBCCCCDDDDEEEE3AA5C34371567BD2".into(),
            emails: vec![],
        }];
        let present = parse_github_gpg_keys(
            r#"[{"id": 1, "key_id": "3aa5c34371567bd2", "emails": [], "revoked": false}]"#,
            now(),
        )
        .unwrap();
        let absent = parse_github_gpg_keys(
            r#"[{"id": 2, "key_id": "FFFFFFFFFFFFFFFF", "emails": [], "revoked": false}]"#,
            now(),
        )
        .unwrap();

        assert_eq!(
            gpg_local_notes(&local, &present),
            [LocalNote {
                text: "gpg AAAABBBB…7BD2 present".into(),
                is_missing: false
            }]
        );
        assert_eq!(
            gpg_local_notes(&local, &absent),
            [LocalNote {
                text: "gpg AAAABBBB…7BD2 missing".into(),
                is_missing: true
            }]
        );
    }

    #[test]
    fn suggested_title_is_the_key_comment_else_the_file_name() {
        let commented = local_ssh("id_ed25519.pub", ED25519_LINE);
        let bare = local_ssh(
            "id_work.pub",
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl",
        );

        assert_eq!(commented.suggested_title(), "rc@laptop");
        assert_eq!(bare.suggested_title(), "id_work");
    }

    #[test]
    fn delete_target_names_the_most_exact_identifier_the_row_has() {
        let ssh = KeyTarget::Ssh(Box::new(server_ssh("work-laptop", ED25519_LINE)));
        let unreadable = KeyTarget::Ssh(Box::new(server_ssh("odd", "not a key")));
        let listed = parse_github_gpg_keys(
            r#"[{"id": 1, "key_id": "3AA5C34371567BD2", "emails": [], "revoked": false}]"#,
            now(),
        )
        .unwrap()
        .remove(0);
        let described = GitlabGpgEntry {
            id: 4,
            key: String::new(),
            created_at: None,
        }
        .into_key(parse_gpg_colons(GPG_COLONS, now()).into_iter().next());
        let bare = GitlabGpgEntry {
            id: 4,
            key: String::new(),
            created_at: None,
        }
        .into_key(None);

        assert_eq!(
            ssh.identity(),
            KeyIdentity::fingerprint(ED25519_FINGERPRINT.to_string())
        );
        assert_eq!(
            unreadable.identity(),
            KeyIdentity::fingerprint("unknown".to_string())
        );
        assert_eq!(
            KeyTarget::Gpg(Box::new(listed)).identity(),
            KeyIdentity {
                label: "Key ID",
                value: "3AA5C34371567BD2".to_string()
            }
        );
        assert_eq!(
            KeyTarget::Gpg(Box::new(described)).identity(),
            KeyIdentity::fingerprint("AAAABBBBCCCCDDDDEEEE3AA5C34371567BD2".to_string())
        );
        assert_eq!(
            KeyTarget::Gpg(Box::new(bare)).identity(),
            KeyIdentity {
                label: "ID",
                value: "#4".to_string()
            }
        );
    }

    #[test]
    fn key_material_is_classified_before_it_is_uploaded() {
        let gpg = KeyMaterial::detect(
            "-----BEGIN PGP PUBLIC KEY BLOCK-----\n\nabc\n-----END PGP PUBLIC KEY BLOCK-----\n",
        );

        assert!(matches!(gpg, Ok(KeyMaterial::Gpg { .. })));
        assert!(matches!(
            KeyMaterial::detect(ED25519_LINE),
            Ok(KeyMaterial::Ssh { .. })
        ));
        assert_eq!(
            KeyMaterial::detect("-----BEGIN OPENSSH PRIVATE KEY-----\nabc"),
            Err("the clipboard holds a private key, not a public one".to_string())
        );
        assert_eq!(
            KeyMaterial::detect("hello world"),
            Err("the clipboard holds neither an SSH nor a GPG public key".to_string())
        );
    }

    #[test]
    fn a_pasted_gpg_key_keeps_only_its_armored_block() {
        let pasted = "-----BEGIN PGP PUBLIC KEY BLOCK-----\n\nabc\n\
                      -----END PGP PUBLIC KEY BLOCK-----\nexport TOKEN=secret\n";

        assert_eq!(
            KeyMaterial::detect(pasted),
            Ok(KeyMaterial::Gpg {
                armored: "-----BEGIN PGP PUBLIC KEY BLOCK-----\n\nabc\n\
                          -----END PGP PUBLIC KEY BLOCK-----\n"
                    .to_string()
            })
        );
    }

    #[test]
    fn a_pasted_gpg_key_without_its_end_line_is_refused() {
        assert_eq!(
            KeyMaterial::detect("-----BEGIN PGP PUBLIC KEY BLOCK-----\n\nabc"),
            Err("the clipboard holds an incomplete GPG public key".to_string())
        );
    }
}
