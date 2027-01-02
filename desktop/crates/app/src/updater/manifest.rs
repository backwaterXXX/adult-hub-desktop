//! Manifest verification: Ed25519 signature, schema, package URLs.

use ring::signature::ED25519;
use ring::signature::UnparsedPublicKey;

use super::{UpdateError, UpdateManifest};

/// Helper to decode signature bytes from either raw binary (64 bytes), hex string, or base64.
pub fn decode_signature_bytes(input: &[u8]) -> Option<Vec<u8>> {
    let trimmed = match std::str::from_utf8(input) {
        Ok(s) => s.trim(),
        Err(_) => {
            if input.len() == 64 {
                return Some(input.to_vec());
            }
            return None;
        }
    };

    // If exact 64 bytes raw
    if input.len() == 64 && !trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
        return Some(input.to_vec());
    }

    // Try hex decode (128 hex characters = 64 bytes)
    if trimmed.len() == 128 && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
        let mut bytes = Vec::with_capacity(64);
        for i in (0..128).step_by(2) {
            if let Ok(byte) = u8::from_str_radix(&trimmed[i..i + 2], 16) {
                bytes.push(byte);
            } else {
                return None;
            }
        }
        return Some(bytes);
    }

    // Try standard base64 decode if not hex
    if let Ok(decoded) = simple_base64_decode(trimmed) {
        if decoded.len() == 64 {
            return Some(decoded);
        }
    }

    if input.len() == 64 {
        Some(input.to_vec())
    } else {
        None
    }
}

fn simple_base64_decode(input: &str) -> Result<Vec<u8>, ()> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut clean = input.replace(['\r', '\n', ' '], "");
    while clean.ends_with('=') {
        clean.pop();
    }
    let mut out = Vec::new();
    let mut buf = 0u32;
    let mut bits = 0;
    for &b in clean.as_bytes() {
        let val = match TABLE.iter().position(|&x| x == b) {
            Some(idx) => idx as u32,
            None => return Err(()),
        };
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Ok(out)
}

/// Verify an Ed25519 signature over manifest bytes.
pub fn verify_signature(
    manifest_bytes: &[u8],
    signature_bytes: &[u8],
    public_key_bytes: &[u8],
) -> Result<(), UpdateError> {
    let raw_sig = decode_signature_bytes(signature_bytes).ok_or(UpdateError::InvalidSignature)?;

    if raw_sig.len() != 64 || public_key_bytes.len() != 32 {
        return Err(UpdateError::InvalidSignature);
    }

    let peer_public_key = UnparsedPublicKey::new(&ED25519, public_key_bytes);
    peer_public_key
        .verify(manifest_bytes, &raw_sig)
        .map_err(|_| UpdateError::InvalidSignature)
}

/// Validate manifest URLs and hosts.
pub fn validate_package_urls(
    manifest: &UpdateManifest,
    allowed_hosts: &[&str],
) -> Result<(), UpdateError> {
    // Release notes URL must be HTTPS and stay on a trusted release host.
    if !manifest.release_notes_url.starts_with("https://") {
        return Err(UpdateError::InsecureUrl(manifest.release_notes_url.clone()));
    }
    let notes_url = url::Url::parse(&manifest.release_notes_url)
        .map_err(|e| UpdateError::InsecureUrl(format!("{}: {e}", manifest.release_notes_url)))?;
    let notes_host = notes_url.host_str().unwrap_or("");
    if !allowed_hosts
        .iter()
        .any(|allowed| notes_host == *allowed || notes_host.ends_with(&format!(".{allowed}")))
    {
        return Err(UpdateError::DisallowedHost(notes_host.to_string()));
    }

    for package in manifest
        .packages
        .iter()
        .flat_map(|package| std::iter::once(package).chain(package.runtime_dll.as_deref()))
    {
        if !package.url.starts_with("https://") {
            return Err(UpdateError::InsecureUrl(package.url.clone()));
        }

        let parsed_url = url::Url::parse(&package.url)
            .map_err(|e| UpdateError::InsecureUrl(format!("{}: {e}", package.url)))?;

        let host = parsed_url.host_str().unwrap_or("");
        let is_allowed = allowed_hosts
            .iter()
            .any(|allowed| host == *allowed || host.ends_with(&format!(".{allowed}")));

        if !is_allowed {
            return Err(UpdateError::DisallowedHost(host.to_string()));
        }

        if package.sha256.len() != 64 || !package.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(UpdateError::HashMismatch {
                expected: "64-char hex SHA-256".into(),
                actual: package.sha256.clone(),
            });
        }
    }

    Ok(())
}

/// Parse, verify detached Ed25519 signature, and validate an update manifest.
pub fn parse_and_verify_manifest(
    manifest_bytes: &[u8],
    signature_bytes: &[u8],
    public_key_bytes: &[u8],
    allowed_hosts: &[&str],
) -> Result<UpdateManifest, UpdateError> {
    // 1. Authenticate signature first
    verify_signature(manifest_bytes, signature_bytes, public_key_bytes)?;

    // 2. Parse JSON
    let manifest: UpdateManifest =
        serde_json::from_slice(manifest_bytes).map_err(|e| UpdateError::Json(e.to_string()))?;

    // 3. Check schema version
    if manifest.schema_version != 1 {
        return Err(UpdateError::InvalidSchemaVersion(manifest.schema_version));
    }

    // 4. Validate URLs and hosts
    validate_package_urls(&manifest, allowed_hosts)?;

    Ok(manifest)
}

/// Bind an authenticated manifest to the release being published.
///
/// The host allowlist proves a URL is on GitHub, not that it is the repository
/// being tagged, and it says nothing about the version: a manifest for another
/// repository, or left over from an earlier tag, verifies with the embedded key
/// and still serves the wrong bytes. Release CI passes both expectations, and the
/// published path of every URL has to name the same tag as the version field.
#[allow(dead_code)] // the client's channel is fixed at build time, so it never gates
pub fn gate_release_manifest(
    manifest: &UpdateManifest,
    expected_version: Option<&str>,
    expected_repository: Option<&str>,
) -> Result<(), UpdateError> {
    if let Some(expected) = expected_version {
        if manifest.version != expected {
            return Err(UpdateError::VersionMismatch {
                expected: expected.to_string(),
                actual: manifest.version.clone(),
            });
        }
    }

    let urls: Vec<&str> = manifest
        .packages
        .iter()
        .flat_map(|package| {
            std::iter::once(package.url.as_str())
                .chain(package.runtime_dll.as_deref().map(|dll| dll.url.as_str()))
        })
        .chain(std::iter::once(manifest.release_notes_url.as_str()))
        .collect();

    if let Some(repository) = expected_repository {
        let prefix = format!("https://github.com/{repository}/releases/");
        for url in &urls {
            if !url.starts_with(&prefix) {
                return Err(UpdateError::ForeignRelease {
                    url: url.to_string(),
                    repository: repository.to_string(),
                });
            }
        }
    }

    // A signature proves who wrote the manifest and the version field is a string
    // the same author controls: a manifest that names this version while still
    // linking the files of an earlier tag used to pass the gate untouched.
    if let Some(version) = expected_version {
        let expected_tag = format!("desktop-v{version}");
        for url in &urls {
            let mismatch = || UpdateError::WrongReleaseTag {
                url: url.to_string(),
                expected_tag: expected_tag.clone(),
            };
            let Some((_, tail)) = url.split_once("/releases/") else {
                return Err(mismatch());
            };
            // Only the two published shapes name a release: the asset path
            // `download/<tag>/<file>` and the release page `tag/<tag>`.
            let (kind, rest) = tail.split_once('/').unwrap_or(("", ""));
            let segment = match kind {
                "download" => rest.split('/').next().unwrap_or_default(),
                "tag" => rest,
                _ => return Err(mismatch()),
            };
            if segment != expected_tag {
                return Err(mismatch());
            }
        }
    }

    Ok(())
}

pub(super) fn hex_string(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use std::path::{Path, PathBuf};

    use super::super::{DEFAULT_ALLOWED_HOSTS, EMBEDDED_RELEASE_PUBLIC_KEY};

    #[test]
    fn test_manifest_signature_verification_and_schema() {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let key_pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let public_key = key_pair.public_key().as_ref();

        let manifest_json = r#"{
            "schema_version": 1,
            "version": "0.2.0",
            "release_notes_url": "https://github.com/adult-hub/adult-hub-desktop/releases/tag/v0.2.0",
            "release_notes": "Added updates and improvements",
            "packages": [
                {
                    "platform": "windows",
                    "arch": "x86_64",
                    "package_type": "exe",
                    "url": "https://github.com/adult-hub/adult-hub-desktop/releases/download/v0.2.0/adult-hub-desktop.exe",
                    "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                    "size_bytes": 62000000
                },
                {
                    "platform": "linux",
                    "arch": "x86_64",
                    "package_type": "deb",
                    "url": "https://github.com/adult-hub/adult-hub-desktop/releases/download/v0.2.0/adult-hub-desktop_0.2.0_amd64.deb",
                    "sha256": "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789",
                    "size_bytes": 11000000
                }
            ]
        }"#;

        let sig = key_pair.sign(manifest_json.as_bytes());
        let sig_bytes = sig.as_ref();

        let parsed = parse_and_verify_manifest(
            manifest_json.as_bytes(),
            sig_bytes,
            public_key,
            DEFAULT_ALLOWED_HOSTS,
        )
        .expect("signature verification must succeed");

        assert_eq!(parsed.schema_version, 1);
        assert_eq!(parsed.version, "0.2.0");
        assert_eq!(parsed.packages.len(), 2);

        // Tampered manifest must fail
        let tampered_json = manifest_json.replace("0.2.0", "0.3.0");
        assert!(
            parse_and_verify_manifest(
                tampered_json.as_bytes(),
                sig_bytes,
                public_key,
                DEFAULT_ALLOWED_HOSTS
            )
            .is_err()
        );

        // Corrupted signature must fail
        let mut corrupted_sig = sig_bytes.to_vec();
        corrupted_sig[0] ^= 0xff;
        assert!(
            parse_and_verify_manifest(
                manifest_json.as_bytes(),
                &corrupted_sig,
                public_key,
                DEFAULT_ALLOWED_HOSTS
            )
            .is_err()
        );
    }

    #[test]
    fn test_rejects_unsupported_schema_version() {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let key_pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let public_key = key_pair.public_key().as_ref();

        let manifest_json = r#"{
            "schema_version": 2,
            "version": "0.2.0",
            "release_notes_url": "https://github.com/adult-hub/adult-hub-desktop/releases/tag/v0.2.0",
            "packages": []
        }"#;

        let sig = key_pair.sign(manifest_json.as_bytes());
        let err = parse_and_verify_manifest(
            manifest_json.as_bytes(),
            sig.as_ref(),
            public_key,
            DEFAULT_ALLOWED_HOSTS,
        )
        .unwrap_err();

        match err {
            UpdateError::InvalidSchemaVersion(v) => assert_eq!(v, 2),
            other => panic!("expected InvalidSchemaVersion, got {other:?}"),
        }
    }

    #[test]
    fn test_rejects_insecure_or_disallowed_hosts() {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let key_pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let public_key = key_pair.public_key().as_ref();

        // HTTP instead of HTTPS
        let insecure_json = r#"{
            "schema_version": 1,
            "version": "0.2.0",
            "release_notes_url": "http://github.com/adult-hub/releases",
            "packages": []
        }"#;
        let sig = key_pair.sign(insecure_json.as_bytes());
        assert!(
            parse_and_verify_manifest(
                insecure_json.as_bytes(),
                sig.as_ref(),
                public_key,
                DEFAULT_ALLOWED_HOSTS
            )
            .is_err()
        );

        // Disallowed external domain
        let disallowed_json = r#"{
            "schema_version": 1,
            "version": "0.2.0",
            "release_notes_url": "https://github.com/adult-hub/releases",
            "packages": [
                {
                    "platform": "windows",
                    "arch": "x86_64",
                    "package_type": "exe",
                    "url": "https://malicious-server.example.com/download.exe",
                    "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                    "size_bytes": 100
                }
            ]
        }"#;
        let sig2 = key_pair.sign(disallowed_json.as_bytes());
        let err = parse_and_verify_manifest(
            disallowed_json.as_bytes(),
            sig2.as_ref(),
            public_key,
            DEFAULT_ALLOWED_HOSTS,
        )
        .unwrap_err();

        match err {
            UpdateError::DisallowedHost(host) => assert_eq!(host, "malicious-server.example.com"),
            other => panic!("expected DisallowedHost, got {other:?}"),
        }
    }

    fn manifest_directories() -> Vec<PathBuf> {
        let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        vec![
            crate_dir.join("bin"),
            crate_dir.join("../../bin"),
            crate_dir.join("../../../bin"),
            PathBuf::from("/work/bin"),
        ]
    }

    /// Publication expectations exported by the release workflow's gate, unset
    /// for an ordinary client run.
    fn publication_expectations() -> (Option<String>, Option<String>) {
        let expectation = |name: &str| {
            std::env::var(name)
                .ok()
                .filter(|value| !value.trim().is_empty())
        };
        (
            expectation("ADULT_HUB_EXPECTED_MANIFEST_VERSION"),
            expectation("ADULT_HUB_EXPECTED_RELEASE_REPOSITORY"),
        )
    }

    fn test_key_pair() -> Ed25519KeyPair {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap()
    }

    /// Push a synthetic manifest through the client's own verification, i.e. the
    /// state a release that passed the signature gate is in.
    fn authenticated(json: &str, key_pair: &Ed25519KeyPair) -> UpdateManifest {
        let signature = key_pair.sign(json.as_bytes());
        parse_and_verify_manifest(
            json.as_bytes(),
            signature.as_ref(),
            key_pair.public_key().as_ref(),
            DEFAULT_ALLOWED_HOSTS,
        )
        .expect("synthetic manifest must authenticate with its own key")
    }

    const RELEASED: &str = r#"{
        "schema_version": 1,
        "version": "0.2.112",
        "release_notes_url": "https://github.com/backwaterXXX/adult-hub-desktop/releases/tag/desktop-v0.2.112",
        "packages": [
            {
                "platform": "windows",
                "arch": "x86_64",
                "package_type": "exe",
                "url": "https://github.com/backwaterXXX/adult-hub-desktop/releases/download/desktop-v0.2.112/adult-hub-desktop.exe",
                "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                "size_bytes": 62000000,
                "runtime_dll": {
                    "platform": "windows",
                    "arch": "x86_64",
                    "package_type": "runtime-dll",
                    "url": "https://github.com/backwaterXXX/adult-hub-desktop/releases/download/desktop-v0.2.112/libmpv-2.dll",
                    "sha256": "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789",
                    "size_bytes": 120000000
                }
            }
        ]
    }"#;

    const RELEASE_REPOSITORY: &str = "backwaterXXX/adult-hub-desktop";

    /// The gate exactly as the release workflow calls it: this tag, this repository.
    fn gate_for_this_release(manifest: &UpdateManifest) -> Result<(), UpdateError> {
        gate_release_manifest(manifest, Some("0.2.112"), Some(RELEASE_REPOSITORY))
    }

    #[test]
    fn test_release_gate_accepts_the_matching_release() {
        let key_pair = test_key_pair();
        let manifest = authenticated(RELEASED, &key_pair);
        gate_for_this_release(&manifest).expect("this manifest is the release it claims to be");
    }

    #[test]
    fn test_release_gate_without_expectations_leaves_clients_alone() {
        let key_pair = test_key_pair();
        let manifest = authenticated(RELEASED, &key_pair);
        gate_release_manifest(&manifest, None, None)
            .expect("a client already knows its channel, so nothing is added");
    }

    #[test]
    fn test_release_gate_rejects_a_signed_manifest_for_another_repository() {
        // scripts/sign-release.sh used to fall back to this pair on its own, and
        // the host allowlist cannot tell the two apart: both are github.com.
        let foreign = RELEASED.replace(RELEASE_REPOSITORY, "adult-hub/adult-hub-desktop");
        let key_pair = test_key_pair();
        let manifest = authenticated(&foreign, &key_pair);
        let err = gate_for_this_release(&manifest).unwrap_err();
        assert!(
            matches!(err, UpdateError::ForeignRelease { .. }),
            "expected ForeignRelease, got {err:?}"
        );
    }

    #[test]
    fn test_release_gate_rejects_a_runtime_dll_from_another_repository() {
        let foreign = RELEASED.replace(
            "backwaterXXX/adult-hub-desktop/releases/download/desktop-v0.2.112/libmpv-2.dll",
            "attacker/mirror/releases/download/desktop-v0.2.112/libmpv-2.dll",
        );
        let key_pair = test_key_pair();
        let manifest = authenticated(&foreign, &key_pair);
        let err = gate_for_this_release(&manifest).unwrap_err();
        match err {
            UpdateError::ForeignRelease { url, .. } => assert!(url.ends_with("libmpv-2.dll")),
            other => panic!("expected ForeignRelease, got {other:?}"),
        }
    }

    #[test]
    fn test_release_gate_rejects_a_stale_manifest_version() {
        let stale = RELEASED.replace("0.2.112", "0.2.111");
        let key_pair = test_key_pair();
        let manifest = authenticated(&stale, &key_pair);
        let err = gate_for_this_release(&manifest).unwrap_err();
        match err {
            UpdateError::VersionMismatch { expected, actual } => {
                assert_eq!(expected, "0.2.112");
                assert_eq!(actual, "0.2.111");
            }
            other => panic!("expected VersionMismatch, got {other:?}"),
        }
    }

    #[test]
    fn test_verify_real_generated_manifest_against_embedded_key() {
        let searched = manifest_directories();
        for directory in &searched {
            let manifest_path = directory.join("adult-hub-update-manifest.json");
            let signature_path = directory.join("adult-hub-update-manifest.json.sig");
            if !manifest_path.exists() || !signature_path.exists() {
                continue;
            }
            let manifest_bytes = std::fs::read(&manifest_path).unwrap();
            let signature_bytes = std::fs::read(&signature_path).unwrap();
            let parsed = parse_and_verify_manifest(
                &manifest_bytes,
                &signature_bytes,
                &EMBEDDED_RELEASE_PUBLIC_KEY,
                DEFAULT_ALLOWED_HOSTS,
            )
            .expect("Real generated manifest must authenticate with embedded key");
            assert_eq!(parsed.schema_version, 1);
            assert!(!parsed.version.is_empty());
            assert!(!parsed.packages.is_empty());
            // A signature only proves who wrote the manifest, not which release
            // it describes: without this the gate also passes for a leftover
            // manifest from an earlier tag or another repository.
            let (expected_version, expected_repository) = publication_expectations();
            gate_release_manifest(
                &parsed,
                expected_version.as_deref(),
                expected_repository.as_deref(),
            )
            .expect("the gated manifest must belong to the release being published");
            return;
        }
        // `bin/` only holds a manifest after scripts/sign-release.sh has run, so
        // this used to return without asserting anything and looked like
        // coverage. The release gate sets the variable with the published files.
        assert!(
            std::env::var_os("ADULT_HUB_REQUIRE_REAL_MANIFEST").is_none(),
            "ADULT_HUB_REQUIRE_REAL_MANIFEST is set but no manifest was found in {searched:?}"
        );
        println!("skipping: no generated manifest in {searched:?}");
    }

    #[test]
    fn test_allowed_release_hosts_matching() {
        let is_host_allowed = |host: &str| -> bool {
            DEFAULT_ALLOWED_HOSTS
                .iter()
                .any(|allowed| host == *allowed || host.ends_with(&format!(".{allowed}")))
        };

        // Allowed hosts & subdomains
        assert!(is_host_allowed("github.com"));
        assert!(is_host_allowed("raw.githubusercontent.com"));
        assert!(is_host_allowed("objects.githubusercontent.com"));
        assert!(is_host_allowed("release-assets.githubusercontent.com"));
        assert!(is_host_allowed("any-subdomain.githubusercontent.com"));
        assert!(is_host_allowed("github-cloud.s3.amazonaws.com"));
        assert!(is_host_allowed(
            "github-production-release-asset-2e65be.s3.amazonaws.com"
        ));

        // Disallowed hosts
        assert!(!is_host_allowed("fakegithub.com"));
        assert!(!is_host_allowed("github.com.attacker.com"));
        assert!(!is_host_allowed("malicious-server.example.com"));
        assert!(!is_host_allowed("s3.amazonaws.com"));
    }

    #[test]
    fn test_release_gate_rejects_package_urls_from_another_tag() {
        // The version field still says 0.2.112 and only the published paths were
        // left behind: exactly the shape of a stale manifest from the last tag.
        let stale_paths = RELEASED.replace("desktop-v0.2.112", "desktop-v0.2.111");
        let key_pair = test_key_pair();
        let manifest = authenticated(&stale_paths, &key_pair);
        let err = gate_for_this_release(&manifest).unwrap_err();
        match err {
            UpdateError::WrongReleaseTag { url, expected_tag } => {
                assert_eq!(expected_tag, "desktop-v0.2.112");
                assert!(url.contains("desktop-v0.2.111"), "unexpected url {url}");
            }
            other => panic!("expected WrongReleaseTag, got {other:?}"),
        }
    }

    #[test]
    fn test_release_gate_rejects_a_runtime_dll_url_from_another_tag() {
        let stale_dll = RELEASED.replace(
            "desktop-v0.2.112/libmpv-2.dll",
            "desktop-v0.2.111/libmpv-2.dll",
        );
        let key_pair = test_key_pair();
        let manifest = authenticated(&stale_dll, &key_pair);
        let err = gate_for_this_release(&manifest).unwrap_err();
        match err {
            UpdateError::WrongReleaseTag { url, .. } => assert!(url.ends_with("libmpv-2.dll")),
            other => panic!("expected WrongReleaseTag, got {other:?}"),
        }
    }

    #[test]
    fn test_release_gate_rejects_release_notes_from_another_tag() {
        let stale_notes = RELEASED.replace(
            "releases/tag/desktop-v0.2.112",
            "releases/tag/desktop-v0.2.111",
        );
        let key_pair = test_key_pair();
        let manifest = authenticated(&stale_notes, &key_pair);
        let err = gate_for_this_release(&manifest).unwrap_err();
        match err {
            UpdateError::WrongReleaseTag { url, .. } => {
                assert!(url.ends_with("desktop-v0.2.111"));
            }
            other => panic!("expected WrongReleaseTag, got {other:?}"),
        }
    }

    #[test]
    fn test_release_gate_binds_the_tag_without_a_repository_expectation() {
        // CI sets both expectations, but a caller naming only the version must not
        // accept a manifest whose files live under a different tag.
        let stale_paths = RELEASED.replace("desktop-v0.2.112", "desktop-v0.2.111");
        let key_pair = test_key_pair();
        let manifest = authenticated(&stale_paths, &key_pair);
        let err = gate_release_manifest(&manifest, Some("0.2.112"), None).unwrap_err();
        assert!(
            matches!(err, UpdateError::WrongReleaseTag { .. }),
            "expected WrongReleaseTag, got {err:?}"
        );
    }

    #[test]
    fn test_release_gate_accepts_the_documented_release_url_shapes() {
        // A release notes link and an asset under the same tag are the only shapes
        // the channel serves; the gate must not reject them.
        let key_pair = test_key_pair();
        let manifest = authenticated(RELEASED, &key_pair);
        gate_release_manifest(&manifest, Some("0.2.112"), Some(RELEASE_REPOSITORY))
            .expect("RELEASED is exactly the release it names");
    }
}
