//! Enterprise license keys: a payload of claims plus an Ed25519 signature, issued by the vendor's License
//! Administrator and verified offline by the runner. The apps ship the vendor's **public** keys only, so
//! reverse engineering them cannot produce a valid signature; the private seed exists only in the License
//! Administrator, encrypted at rest.
//!
//! Key format: `base64url_nopad(payloadJSON) + "." + base64url_nopad(signature)`, one line. The payload's
//! fields are in a fixed order (serde writes them in declaration order), but the signature covers the exact
//! bytes, so only the issuer's serialization matters. Verification checks the signature before trusting any
//! field, pins the algorithm and version, and compares the site code in constant time.
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// What an enterprise license can switch on, in `Claims::features`. Keep the order: the License Administrator
/// and the runner both list these.
pub const FEATURES: [&str; 6] = ["saml", "scim", "siem", "compliance", "desktop_egress", "client_reports"];

/// A key's id: the first 16 hex characters of its public key's SHA-256, a routing hint never a trust decision.
pub fn kid(public: &VerifyingKey) -> String {
    hex16(&Sha256::digest(public.as_bytes()))
}

fn hex16(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(16);
    for b in &bytes[..8] {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// The claims of an issued license. Field names are the wire format: the License Administrator writes them,
/// the runner reads them. `deny_unknown_fields` makes a newer format fail closed on older runners instead of
/// silently dropping claims.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Claims {
    /// The format version; only `1` is accepted.
    pub v: u32,
    /// The signature algorithm; only `"ed25519"` is accepted.
    pub alg: String,
    /// Which of the runner's embedded public keys signed this (see [`kid`]).
    pub kid: String,
    /// The license's own id, as issued and shown on receipts.
    pub lid: String,
    pub customer: String,
    pub email: String,
    /// The plan: `team`, `enterprise` or a custom id agreed with the customer.
    pub plan_id: String,
    /// The plan as shown to the customer, e.g. `Enterprise (annual)`.
    pub plan_name: String,
    /// Up to how many team members the plan covers; 0 = unlimited.
    pub seats: u32,
    /// The annual price the customer paid, as issued (their record of it).
    pub price_usd: Option<f64>,
    /// The runner's site code, from Settings → Enterprise; a key issued for another company fails here.
    pub site_code: String,
    pub features: Vec<String>,
    /// Issued at, unix milliseconds.
    pub iat_ms: u64,
    /// Expires at, unix milliseconds: `iat + 1 year` for annual plans.
    pub exp_ms: u64,
    /// How long past `exp_ms` the licensed features stay on while the customer renews.
    pub grace_days: u32,
}

/// The vendor's key pair as the runner embeds it: the key's id and its public key, both hex.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VendorKey {
    pub kid: String,
    /// 64 hex characters.
    pub public: String,
}

/// Signs the claims into a single-line key, in the License Administrator.
pub fn issue(claims: &Claims, key: &SigningKey) -> Result<String, String> {
    let payload = serde_json::to_vec(claims).map_err(|e| e.to_string())?;
    let sig = key.sign(&payload);
    Ok(format!("{}.{}", b64(&payload), b64(&sig.to_bytes())))
}

/// The claims of a key, checked against the vendor's keys, this runner's site code and the clock. Errors say
/// what failed, for the app to show.
pub fn verify(key: &str, site: &str, now_ms: u64, vendor: &[VendorKey]) -> Result<Claims, String> {
    let key = key.trim();
    let (payload, given) = key.split_once('.').ok_or("not a license key (no signature)")?;
    if payload.contains('.') || given.contains('.') {
        return Err("not a license key (too many parts)".into());
    }
    let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    let decode = |s: &str| engine.decode(s).map_err(|_| "malformed license key".to_string());
    let payload = decode(payload)?;
    let sig = <[u8; 64]>::try_from(decode(given)?).map_err(|_| "malformed license key")?;
    let sig = Signature::from(sig);
    // The signature is checked before any claim is read: only a genuine payload gets as far as parsing.
    let public = |k: &VendorKey| VerifyingKey::from_bytes(&hex(&k.public)).ok();
    let signed = vendor.iter().find_map(|k| {
        let v = public(k)?;
        v.verify_strict(&payload, &sig).ok().map(|()| (k, v))
    });
    let (used, _) = signed.ok_or("the signature doesn't match any issued key")?;
    let claims: Claims = serde_json::from_slice(&payload).map_err(|e| format!("invalid claims: {e}"))?;
    if claims.v != 1 {
        return Err(format!("unknown license format v{}", claims.v));
    }
    if claims.alg != "ed25519" {
        return Err(format!("unsupported license algorithm {:?}", claims.alg));
    }
    if !claims.kid.is_empty() && claims.kid != used.kid {
        return Err("the license names a key this runner doesn't carry".into());
    }
    if claims.lid.trim().is_empty() {
        return Err("the license has no id".into());
    }
    if claims.seats > 1_000_000 {
        return Err("the license covers too many seats".into());
    }
    if claims.grace_days > 365 {
        return Err("the grace period is at most a year".into());
    }
    if claims.exp_ms <= claims.iat_ms {
        return Err("the license expires before it was issued".into());
    }
    // Five minutes of clock skew between the issuer and this runner.
    if now_ms + 300_000 < claims.iat_ms {
        return Err("the license was issued in the future".into());
    }
    if !claims.features.iter().all(|f| FEATURES.contains(&f.as_str())) {
        return Err("the license names unknown features".into());
    }
    if !same(claims.site_code.as_bytes(), site.as_bytes()) {
        return Err("this key was issued for another server (site code mismatch)".into());
    }
    Ok(claims)
}

/// Constant-time equality (the site code must not leak through a timing side channel).
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn hex(s: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, b) in hex::decode(s).unwrap_or_default().into_iter().take(32).enumerate() {
        out[i] = b;
    }
    out
}

fn b64(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vendor(key: &SigningKey) -> Vec<VendorKey> {
        let public = hex::encode(key.verifying_key().as_bytes());
        vec![VendorKey { kid: kid(&key.verifying_key()), public }]
    }

    fn claims(site: &str) -> Claims {
        Claims {
            v: 1,
            alg: "ed25519".into(),
            kid: String::new(),
            lid: "l1".into(),
            customer: "Acme".into(),
            email: "it@acme.example".into(),
            plan_id: "enterprise".into(),
            plan_name: "Enterprise (annual)".into(),
            seats: 10,
            price_usd: Some(6000.0),
            site_code: site.into(),
            features: FEATURES.iter().map(|f| f.to_string()).collect(),
            iat_ms: 1_000,
            exp_ms: 1_000 + 365 * 24 * 3600 * 1000,
            grace_days: 30,
        }
    }

    #[test]
    fn a_issued_key_verifies_and_tampering_fails() {
        let key = SigningKey::from_bytes(&[7u8; 32]);
        let site = "0123456789abcdef";
        let mut c = claims(site);
        c.kid = vendor(&key)[0].kid.clone();
        let issued = issue(&c, &key).unwrap();
        assert_eq!(verify(&issued, site, c.iat_ms, &vendor(&key)).unwrap(), c);
        // Whitespace around the key is fine (paste from email).
        assert!(verify(&format!("  {issued}\n"), site, c.iat_ms, &vendor(&key)).is_ok());
        // Every other deviation fails with a reason.
        let bad = |k: &str| verify(k, site, c.iat_ms, &vendor(&key)).unwrap_err();
        assert_eq!(bad("not a key"), "not a license key (no signature)");
        assert_eq!(bad(&issued[..issued.len() - 2]), "malformed license key");
        let mut tampered = issued.clone().into_bytes();
        tampered[5] = if tampered[5] == b'A' { b'B' } else { b'A' };
        assert!(bad(&String::from_utf8(tampered).unwrap()).contains("signature"));
        let mut other_site = c.clone();
        other_site.site_code = "ffffffffffffffff".into();
        assert!(bad(&issue(&other_site, &key).unwrap()).contains("another server"));
        let mut wrong_alg = c.clone();
        wrong_alg.alg = "hs256".into();
        assert!(bad(&issue(&wrong_alg, &key).unwrap()).contains("unsupported"));
        let mut unknown = c.clone();
        unknown.features.push("everything".into());
        assert!(bad(&issue(&unknown, &key).unwrap()).contains("unknown features"));
        let mut future = c.clone();
        future.iat_ms = 10_000_000;
        assert!(bad(&issue(&future, &key).unwrap()).contains("future"));
        // A second key the runner doesn't carry: the signature must not verify.
        let stranger = SigningKey::from_bytes(&[9u8; 32]);
        assert!(bad(&issue(&c, &stranger).unwrap()).contains("doesn't match"));
        // Field order in the JSON doesn't matter to the verifier (the signature covers the raw bytes).
        let reordered = serde_json::to_string(&c).unwrap();
        let sig = key.sign(reordered.as_bytes());
        let key_text = format!("{}.{}", b64(reordered.as_bytes()), b64(&sig.to_bytes()));
        assert!(verify(&key_text, site, c.iat_ms, &vendor(&key)).is_ok());
    }

    #[test]
    fn legacy_agency_team_and_studio_claims_still_verify() {
        let key = SigningKey::from_bytes(&[7u8; 32]);
        let site = "0123456789abcdef";
        for (id, name) in [
            ("agency", "Agency (legacy, monthly)"),
            ("agency_plus", "Agency+ (legacy, monthly)"),
            ("team", "Team (legacy)"),
            ("studio", "Studio (one-time)"),
        ] {
            let mut c = claims(site);
            c.plan_id = id.into();
            c.plan_name = name.into();
            c.features = vec!["desktop_egress".into(), "client_reports".into()];
            let issued = issue(&c, &key).unwrap();
            assert_eq!(verify(&issued, site, c.iat_ms, &vendor(&key)).unwrap().plan_id, id);
        }
    }

    #[test]
    fn unknown_claims_and_wrong_kids_fail_closed() {
        let key = SigningKey::from_bytes(&[7u8; 32]);
        let c = claims("0123456789abcdef");
        // A newer format adds a field: an older runner refuses it instead of ignoring the field.
        let newer = serde_json::to_string(&c).unwrap().replace("\"v\":1", "\"v\":1,\"future\":true");
        let sig = key.sign(newer.as_bytes());
        assert!(
            verify(
                &format!("{}.{}", b64(newer.as_bytes()), b64(&sig.to_bytes())),
                "0123456789abcdef",
                c.iat_ms,
                &vendor(&key)
            )
            .unwrap_err()
            .contains("invalid claims")
        );
        // A key id this runner doesn't carry is refused even when the signature is good for another key.
        let mut other = vendor(&SigningKey::from_bytes(&[9u8; 32]));
        other[0].kid = vendor(&key)[0].kid.clone();
        assert!(
            verify(&issue(&c, &key).unwrap(), "0123456789abcdef", c.iat_ms, &other)
                .unwrap_err()
                .contains("doesn't match")
        );
    }
}
