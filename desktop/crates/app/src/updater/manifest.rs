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
}
