//! Multi-frame origin and ancestor chain verification for Vault UI and site credential autofill.
//!
//! Note on trust boundary: the `/v1/vault` `verify_autofill_target` action is a diagnostic and
//! verification bridge for the Vault extension UI. Actual page credential autofill injection MUST
//! construct [`FrameOriginChain`] natively from the CEF `CefFrame` ancestor hierarchy inside the
//! host process rather than trusting page-supplied origin strings.

use super::{health::is_bidi_or_format_char, payment_policy};
use serde::Deserialize;
use url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameOriginChain {
    /// Ordered frame origins from the top-level main frame down to the target input frame.
    pub ancestors_top_to_target: Vec<String>,
    pub target_is_main: bool,
    pub target_sandboxed_opaque: bool,
    pub field_type: AutofillFieldKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutofillFieldKind {
    Username,
    Password,
    #[serde(alias = "totp")]
    TotpCode,
    IdentityFullName,
    IdentityEmail,
    IdentityPhone,
    IdentityAddress,
    IdentityPostalCode,
    CardNumber,
    CardHolder,
    CardExpiryMonth,
    CardExpiryYear,
    CardExpiryMmYy,
    Other,
}

impl AutofillFieldKind {
    pub const fn is_totp(self) -> bool {
        matches!(self, Self::TotpCode)
    }

    pub const fn is_identity(self) -> bool {
        matches!(
            self,
            Self::IdentityFullName
                | Self::IdentityEmail
                | Self::IdentityPhone
                | Self::IdentityAddress
                | Self::IdentityPostalCode
        )
    }

    pub const fn is_card(self) -> bool {
        matches!(
            self,
            Self::CardNumber
                | Self::CardHolder
                | Self::CardExpiryMonth
                | Self::CardExpiryYear
                | Self::CardExpiryMmYy
        )
    }
}

/// Returns `true` when `kind` is eligible for live host-only TOTP code autofill injection.
pub const fn is_totp_compatible_field(kind: AutofillFieldKind) -> bool {
    kind.is_totp()
}

/// Returns `true` when `kind` is an encrypted personal identity autofill field.
pub const fn is_identity_field(kind: AutofillFieldKind) -> bool {
    kind.is_identity()
}

/// Returns `true` when `kind` is a payment card autofill field requiring strict HTTPS + explicit confirmation.
pub const fn is_card_field(kind: AutofillFieldKind) -> bool {
    kind.is_card()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutofillDecision {
    Allow,
    DenyCrossOriginAncestor,
    DenyInsecureScheme,
    DenyOpaqueSandbox,
    DenyOriginMismatch,
}

impl AutofillDecision {
    pub const fn as_code(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::DenyCrossOriginAncestor => "deny_cross_origin_ancestor",
            Self::DenyInsecureScheme => "deny_insecure_scheme",
            Self::DenyOpaqueSandbox => "deny_opaque_sandbox",
            Self::DenyOriginMismatch => "deny_origin_mismatch",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CanonicalOrigin {
    scheme: String,
    host: String,
    port: u16,
}

enum OriginParseError {
    Opaque,
    InsecureScheme,
    Invalid,
}

fn parse_autofill_origin_with_policy(
    raw: &str,
    strict_https_only: bool,
) -> Result<CanonicalOrigin, OriginParseError> {
    if raw
        .chars()
        .any(|ch| ch.is_control() || is_bidi_or_format_char(ch))
    {
        return Err(OriginParseError::Invalid);
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(OriginParseError::Invalid);
    }
    if trimmed.eq_ignore_ascii_case("null") {
        return Err(OriginParseError::Opaque);
    }
    let url = Url::parse(trimmed).map_err(|_| OriginParseError::Invalid)?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(OriginParseError::Invalid);
    }
    if url.port() == Some(0) {
        return Err(OriginParseError::Invalid);
    }
    let scheme = url.scheme().to_ascii_lowercase();
    let Some(host_raw) = url.host_str() else {
        return Err(match scheme.as_str() {
            "data" | "blob" | "about" | "javascript" => OriginParseError::Opaque,
            _ => OriginParseError::InsecureScheme,
        });
    };
    let host = host_raw.to_ascii_lowercase();
    let allowed_scheme = match scheme.as_str() {
        "https" => !host.is_empty(),
        "http" if !strict_https_only => host == "localhost" || host == "127.0.0.1",
        _ => false,
    };
    if !allowed_scheme {
        return Err(OriginParseError::InsecureScheme);
    }
    let Some(port) = url.port_or_known_default() else {
        return Err(OriginParseError::Invalid);
    };
    Ok(CanonicalOrigin { scheme, host, port })
}

/// Verifies whether saved credentials for `saved_origin` may be autofilled into `chain`:
/// 1. Credential & Identity fields accept `https://` or `http://localhost` / `http://127.0.0.1`.
///    Payment `Card*` fields strictly require `https://` (rejecting all `http://` including loopback)
///    and main-frame-only execution (`target_is_main == true && ancestors.len() == 1`).
/// 2. `target_sandboxed_opaque == true` (or any `"null"` opaque origin) is unconditionally denied.
/// 3. Every frame in `ancestors_top_to_target` (top -> ... -> target) must match `saved_origin`
///    in exact `(scheme, host, port)` to block cross-origin iframe clickjacking/credential theft.
pub fn verify_autofill_target(saved_origin: &str, chain: &FrameOriginChain) -> AutofillDecision {
    if chain.target_sandboxed_opaque {
        return AutofillDecision::DenyOpaqueSandbox;
    }
    if matches!(chain.field_type, AutofillFieldKind::Other) {
        return AutofillDecision::DenyOriginMismatch;
    }
    if chain
        .ancestors_top_to_target
        .iter()
        .any(|entry| entry.trim().eq_ignore_ascii_case("null"))
    {
        return AutofillDecision::DenyOpaqueSandbox;
    }

    let strict_https_only = chain.field_type.is_card();

    let expected = match parse_autofill_origin_with_policy(saved_origin, strict_https_only) {
        Ok(origin) => origin,
        Err(OriginParseError::Opaque) => return AutofillDecision::DenyOpaqueSandbox,
        Err(OriginParseError::InsecureScheme) => return AutofillDecision::DenyInsecureScheme,
        Err(OriginParseError::Invalid) => return AutofillDecision::DenyOriginMismatch,
    };

    let Some(target_raw) = chain.ancestors_top_to_target.last() else {
        return AutofillDecision::DenyOriginMismatch;
    };
    let target = match parse_autofill_origin_with_policy(target_raw, strict_https_only) {
        Ok(origin) => origin,
        Err(OriginParseError::Opaque) => return AutofillDecision::DenyOpaqueSandbox,
        Err(OriginParseError::InsecureScheme) => return AutofillDecision::DenyInsecureScheme,
        Err(OriginParseError::Invalid) => return AutofillDecision::DenyOriginMismatch,
    };
    if target != expected {
        return AutofillDecision::DenyOriginMismatch;
    }

    if chain.target_is_main && chain.ancestors_top_to_target.len() != 1 {
        return AutofillDecision::DenyCrossOriginAncestor;
    }
    if !chain.target_is_main
        && (strict_https_only || chain.ancestors_top_to_target.len() < 2)
    {
        return AutofillDecision::DenyCrossOriginAncestor;
    }

    let ancestor_count = chain.ancestors_top_to_target.len().saturating_sub(1);
    for ancestor_raw in &chain.ancestors_top_to_target[..ancestor_count] {
        match parse_autofill_origin_with_policy(ancestor_raw, strict_https_only) {
            Ok(ancestor) if ancestor == expected => {}
            Err(OriginParseError::Opaque) => return AutofillDecision::DenyOpaqueSandbox,
            _ => return AutofillDecision::DenyCrossOriginAncestor,
        }
    }

    AutofillDecision::Allow
}

/// Default allowlist of trusted third-party payment service provider (PSP) iframe hosts
/// permitted to host `Card*` inputs inside a verified top-level `https://` merchant frame.
pub const DEFAULT_TRUSTED_PAYMENT_IFRAME_HOSTS: &[&str] = &[
    "js.stripe.com",
    "checkout.stripe.com",
    "pay.google.com",
    "js.tosspayments.com",
    "pay.toss.im",
    "stdpay.inicis.com",
    "cdn.iamport.kr",
];

fn format_canonical_https_origin(origin: &CanonicalOrigin) -> String {
    if origin.port == 443 {
        format!("{}://{}", origin.scheme, origin.host)
    } else {
        format!("{}://{}:{}", origin.scheme, origin.host, origin.port)
    }
}

/// Verifies a payment `Card*` or credential autofill target with explicit support for
/// 2-level cross-origin trusted PSP payment iframes (`merchant_origin` -> `trusted_psp_host`).
///
/// - Same-origin card/non-card behavior matches [`verify_autofill_target`], returning `Ok(None)`.
/// - Cross-origin trusted payment iframes are permitted ONLY when:
///   1. `chain.field_type.is_card()`,
///   2. `!chain.target_is_main && chain.ancestors_top_to_target.len() == 2`,
///   3. `!chain.target_sandboxed_opaque` and no `"null"` opaque origins,
///   4. Both top and child frames use strict `https://` without userinfo,
///   5. Top frame canonical origin equals `merchant_origin`,
///   6. Child frame host (lowercase) matches `trusted_psp_hosts`.
///
/// Returns `Ok(Some(canonical_child_origin))` on trusted PSP match.
pub fn verify_card_autofill_target_with_trusted_psp(
    chain: &FrameOriginChain,
    merchant_origin: &str,
    trusted_psp_hosts: &[&str],
) -> Result<Option<String>, AutofillDecision> {
    if chain.target_sandboxed_opaque
        || chain
            .ancestors_top_to_target
            .iter()
            .any(|entry| entry.trim().eq_ignore_ascii_case("null"))
    {
        return Err(AutofillDecision::DenyOpaqueSandbox);
    }

    let base_decision = verify_autofill_target(merchant_origin, chain);
    if base_decision == AutofillDecision::Allow {
        return Ok(None);
    }

    if !chain.field_type.is_card()
        || chain.target_is_main
        || chain.ancestors_top_to_target.len() != 2
    {
        return Err(base_decision);
    }

    let expected_merchant = match parse_autofill_origin_with_policy(merchant_origin, true) {
        Ok(origin) => origin,
        Err(OriginParseError::Opaque) => return Err(AutofillDecision::DenyOpaqueSandbox),
        Err(OriginParseError::InsecureScheme) => return Err(AutofillDecision::DenyInsecureScheme),
        Err(OriginParseError::Invalid) => return Err(AutofillDecision::DenyOriginMismatch),
    };

    let top = match parse_autofill_origin_with_policy(&chain.ancestors_top_to_target[0], true) {
        Ok(origin) => origin,
        Err(OriginParseError::Opaque) => return Err(AutofillDecision::DenyOpaqueSandbox),
        Err(OriginParseError::InsecureScheme) => return Err(AutofillDecision::DenyInsecureScheme),
        Err(OriginParseError::Invalid) => return Err(AutofillDecision::DenyCrossOriginAncestor),
    };
    if top != expected_merchant {
        return Err(AutofillDecision::DenyCrossOriginAncestor);
    }

    let child = match parse_autofill_origin_with_policy(&chain.ancestors_top_to_target[1], true) {
        Ok(origin) => origin,
        Err(OriginParseError::Opaque) => return Err(AutofillDecision::DenyOpaqueSandbox),
        Err(OriginParseError::InsecureScheme) => return Err(AutofillDecision::DenyInsecureScheme),
        Err(OriginParseError::Invalid) => return Err(AutofillDecision::DenyOriginMismatch),
    };

    let child_host = child.host.trim_end_matches('.').to_ascii_lowercase();
    let psp_trusted = !child_host.is_empty()
        && trusted_psp_hosts.iter().any(|allowed| {
            let clean = allowed.trim().trim_end_matches('.').to_ascii_lowercase();
            !clean.is_empty() && clean == child_host
        });
    if !psp_trusted {
        return Err(base_decision);
    }

    Ok(Some(format_canonical_https_origin(&child)))
}

/// Verifies a payment `Card*` autofill target strictly against an active, unexpired
/// [`payment_policy::CardPolicy`], enforcing `https://`-only, `allowed_merchants`, and main frame.
pub fn verify_card_autofill_target(
    policy: &payment_policy::CardPolicy,
    chain: &FrameOriginChain,
    now_unix: u64,
) -> AutofillDecision {
    if !chain.field_type.is_card() {
        return AutofillDecision::DenyOriginMismatch;
    }
    if chain.target_sandboxed_opaque
        || chain
            .ancestors_top_to_target
            .iter()
            .any(|entry| entry.trim().eq_ignore_ascii_case("null"))
    {
        return AutofillDecision::DenyOpaqueSandbox;
    }
    let Some(target_raw) = chain.ancestors_top_to_target.last() else {
        return AutofillDecision::DenyOriginMismatch;
    };
    if let Err(err) = parse_autofill_origin_with_policy(target_raw, true) {
        return match err {
            OriginParseError::Opaque => AutofillDecision::DenyOpaqueSandbox,
            OriginParseError::InsecureScheme => AutofillDecision::DenyInsecureScheme,
            OriginParseError::Invalid => AutofillDecision::DenyOriginMismatch,
        };
    }
    if !chain.target_is_main || chain.ancestors_top_to_target.len() != 1 {
        return AutofillDecision::DenyCrossOriginAncestor;
    }
    if policy.validate().is_err() || !policy.enabled {
        return AutofillDecision::DenyOriginMismatch;
    }
    let Ok(now_i64) = i64::try_from(now_unix) else {
        return AutofillDecision::DenyOriginMismatch;
    };
    let (now_year, now_month) = payment_policy::unix_secs_to_year_month(now_i64);
    if (i32::from(policy.exp_year), policy.exp_month) < (now_year, now_month) {
        return AutofillDecision::DenyOriginMismatch;
    }

    for merchant in &policy.allowed_merchants {
        if verify_autofill_target(merchant, chain) == AutofillDecision::Allow {
            return AutofillDecision::Allow;
        }
    }
    AutofillDecision::DenyOriginMismatch
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chain(origins: &[&str], target_is_main: bool, opaque: bool) -> FrameOriginChain {
        FrameOriginChain {
            ancestors_top_to_target: origins.iter().map(|s| (*s).to_owned()).collect(),
            target_is_main,
            target_sandboxed_opaque: opaque,
            field_type: AutofillFieldKind::Password,
        }
    }

    #[test]
    fn allows_exact_same_origin_main_and_same_origin_nested_frames() {
        assert_eq!(
            verify_autofill_target(
                "https://login.example.com",
                &chain(&["https://login.example.com/signin"], true, false),
            ),
            AutofillDecision::Allow
        );
        // Same-origin nested iframe with explicit default port 443 matches implicit 443
        assert_eq!(
            verify_autofill_target(
                "https://login.example.com",
                &chain(
                    &[
                        "https://login.example.com/portal",
                        "https://login.example.com:443/embed/auth"
                    ],
                    false,
                    false,
                ),
            ),
            AutofillDecision::Allow
        );
        // Localhost and 127.0.0.1 over HTTP are explicitly permitted for non-Card fields
        assert_eq!(
            verify_autofill_target(
                "http://localhost:8080",
                &chain(&["http://localhost:8080/login"], true, false),
            ),
            AutofillDecision::Allow
        );
        assert_eq!(
            verify_autofill_target(
                "http://127.0.0.1:3000",
                &chain(&["http://127.0.0.1:3000/auth"], true, false),
            ),
            AutofillDecision::Allow
        );
    }

    #[test]
    fn blocks_cross_origin_ancestor_clickjacking_and_subdomain_or_port_mismatch() {
        // Attacker top frame embeds legitimate login iframe -> DenyCrossOriginAncestor
        assert_eq!(
            verify_autofill_target(
                "https://bank.example.com",
                &chain(
                    &[
                        "https://evil-attacker.example",
                        "https://bank.example.com/login"
                    ],
                    false,
                    false,
                ),
            ),
            AutofillDecision::DenyCrossOriginAncestor
        );
        // Grandparent attacker -> same-origin parent -> target -> still DenyCrossOriginAncestor
        assert_eq!(
            verify_autofill_target(
                "https://bank.example.com",
                &chain(
                    &[
                        "https://evil.example",
                        "https://bank.example.com/frame1",
                        "https://bank.example.com/login"
                    ],
                    false,
                    false,
                ),
            ),
            AutofillDecision::DenyCrossOriginAncestor
        );
        // Port mismatch
        assert_eq!(
            verify_autofill_target(
                "https://bank.example.com:443",
                &chain(&["https://bank.example.com:8443/login"], true, false),
            ),
            AutofillDecision::DenyOriginMismatch
        );
        // Subdomain mismatch
        assert_eq!(
            verify_autofill_target(
                "https://bank.example.com",
                &chain(&["https://phish.bank.example.com/login"], true, false),
            ),
            AutofillDecision::DenyOriginMismatch
        );
        // Subframe (`target_is_main == false`) with missing parent chain (len == 1) MUST fail closed!
        assert_eq!(
            verify_autofill_target(
                "https://bank.example.com",
                &chain(&["https://bank.example.com/login"], false, false),
            ),
            AutofillDecision::DenyCrossOriginAncestor
        );
        // Non-credential field type (`AutofillFieldKind::Other`) is rejected
        let mut other_field = chain(&["https://bank.example.com/login"], true, false);
        other_field.field_type = AutofillFieldKind::Other;
        assert_eq!(
            verify_autofill_target("https://bank.example.com", &other_field),
            AutofillDecision::DenyOriginMismatch
        );
    }

    #[test]
    fn blocks_sandboxed_opaque_and_insecure_non_loopback_schemes() {
        assert_eq!(
            verify_autofill_target(
                "https://bank.example.com",
                &chain(&["https://bank.example.com/login"], false, true),
            ),
            AutofillDecision::DenyOpaqueSandbox
        );
        assert_eq!(
            verify_autofill_target(
                "https://bank.example.com",
                &chain(&["null", "https://bank.example.com/login"], false, false),
            ),
            AutofillDecision::DenyOpaqueSandbox
        );
        assert_eq!(
            verify_autofill_target(
                "http://bank.example.com",
                &chain(&["http://bank.example.com/login"], true, false),
            ),
            AutofillDecision::DenyInsecureScheme
        );
        assert_eq!(
            verify_autofill_target(
                "https://bank.example.com",
                &chain(&["http://bank.example.com/login"], true, false),
            ),
            AutofillDecision::DenyInsecureScheme
        );
        assert_eq!(
            verify_autofill_target(
                "file:///C:/login.html",
                &chain(&["file:///C:/login.html"], true, false),
            ),
            AutofillDecision::DenyInsecureScheme
        );
    }

    #[test]
    fn card_fields_forbid_loopback_http_and_subframes_and_enforce_card_policy() {
        for kind in [
            AutofillFieldKind::CardNumber,
            AutofillFieldKind::CardHolder,
            AutofillFieldKind::CardExpiryMonth,
            AutofillFieldKind::CardExpiryYear,
            AutofillFieldKind::CardExpiryMmYy,
        ] {
            let mut local_chain = chain(&["http://localhost:8080/checkout"], true, false);
            local_chain.field_type = kind;
            assert_eq!(
                verify_autofill_target("http://localhost:8080", &local_chain),
                AutofillDecision::DenyInsecureScheme
            );

            let mut ip_chain = chain(&["http://127.0.0.1:3000/checkout"], true, false);
            ip_chain.field_type = kind;
            assert_eq!(
                verify_autofill_target("http://127.0.0.1:3000", &ip_chain),
                AutofillDecision::DenyInsecureScheme
            );

            let mut iframe_chain = chain(
                &[
                    "https://shop.example.com/checkout",
                    "https://shop.example.com/card-iframe",
                ],
                false,
                false,
            );
            iframe_chain.field_type = kind;
            assert_eq!(
                verify_autofill_target("https://shop.example.com", &iframe_chain),
                AutofillDecision::DenyCrossOriginAncestor
            );

            let mut main_https = chain(&["https://shop.example.com/checkout"], true, false);
            main_https.field_type = kind;
            assert_eq!(
                verify_autofill_target("https://shop.example.com", &main_https),
                AutofillDecision::Allow
            );
        }

        let mut policy = payment_policy::CardPolicy {
            card_id: "card-1".into(),
            label: "Naru Visa".into(),
            last4: "4242".into(),
            brand: payment_policy::CardBrand::Visa,
            exp_month: 12,
            exp_year: 2028,
            currency: "KRW".into(),
            per_tx_limit_minor: 100_000,
            daily_limit_minor: Some(200_000),
            monthly_limit_minor: 500_000,
            allowed_merchants: vec!["https://shop.example.com".into()],
            enabled: true,
        };
        let now_ok = 1_795_478_400u64; // 2026-11-24

        let mut ok_chain = chain(&["https://shop.example.com/pay"], true, false);
        ok_chain.field_type = AutofillFieldKind::CardNumber;
        assert_eq!(
            verify_card_autofill_target(&policy, &ok_chain, now_ok),
            AutofillDecision::Allow
        );

        let mut http_local = chain(&["http://localhost:8080/pay"], true, false);
        http_local.field_type = AutofillFieldKind::CardNumber;
        assert_eq!(
            verify_card_autofill_target(&policy, &http_local, now_ok),
            AutofillDecision::DenyInsecureScheme
        );

        let mut other_merchant = chain(&["https://other.example.com/pay"], true, false);
        other_merchant.field_type = AutofillFieldKind::CardNumber;
        assert_eq!(
            verify_card_autofill_target(&policy, &other_merchant, now_ok),
            AutofillDecision::DenyOriginMismatch
        );

        // Expired card denied
        assert_eq!(
            verify_card_autofill_target(&policy, &ok_chain, 1_893_456_000),
            AutofillDecision::DenyOriginMismatch
        );

        // Disabled card denied
        policy.enabled = false;
        assert_eq!(
            verify_card_autofill_target(&policy, &ok_chain, now_ok),
            AutofillDecision::DenyOriginMismatch
        );
    }

    #[test]
    fn decision_codes_and_field_kind_deserialization_match_bridge_contract() {
        assert_eq!(AutofillDecision::Allow.as_code(), "allow");
        assert_eq!(
            AutofillDecision::DenyCrossOriginAncestor.as_code(),
            "deny_cross_origin_ancestor"
        );
        assert_eq!(
            AutofillDecision::DenyInsecureScheme.as_code(),
            "deny_insecure_scheme"
        );
        assert_eq!(
            AutofillDecision::DenyOpaqueSandbox.as_code(),
            "deny_opaque_sandbox"
        );
        assert_eq!(
            AutofillDecision::DenyOriginMismatch.as_code(),
            "deny_origin_mismatch"
        );
        for (raw, expected) in [
            ("\"username\"", AutofillFieldKind::Username),
            ("\"password\"", AutofillFieldKind::Password),
            ("\"totp_code\"", AutofillFieldKind::TotpCode),
            ("\"totp\"", AutofillFieldKind::TotpCode),
            ("\"identity_full_name\"", AutofillFieldKind::IdentityFullName),
            ("\"identity_email\"", AutofillFieldKind::IdentityEmail),
            ("\"identity_phone\"", AutofillFieldKind::IdentityPhone),
            ("\"identity_address\"", AutofillFieldKind::IdentityAddress),
            (
                "\"identity_postal_code\"",
                AutofillFieldKind::IdentityPostalCode,
            ),
            ("\"card_number\"", AutofillFieldKind::CardNumber),
            ("\"card_holder\"", AutofillFieldKind::CardHolder),
            ("\"card_expiry_month\"", AutofillFieldKind::CardExpiryMonth),
            ("\"card_expiry_year\"", AutofillFieldKind::CardExpiryYear),
            ("\"card_expiry_mm_yy\"", AutofillFieldKind::CardExpiryMmYy),
            ("\"other\"", AutofillFieldKind::Other),
        ] {
            assert_eq!(
                serde_json::from_str::<AutofillFieldKind>(raw).unwrap(),
                expected
            );
        }
        assert!(is_totp_compatible_field(AutofillFieldKind::TotpCode));
        assert!(!is_totp_compatible_field(AutofillFieldKind::Password));
        assert!(!is_totp_compatible_field(AutofillFieldKind::Username));
        assert!(!is_totp_compatible_field(AutofillFieldKind::Other));
        assert!(is_identity_field(AutofillFieldKind::IdentityFullName));
        assert!(!is_identity_field(AutofillFieldKind::CardNumber));
        assert!(is_card_field(AutofillFieldKind::CardNumber));
        assert!(!is_card_field(AutofillFieldKind::IdentityEmail));
        assert!(serde_json::from_str::<AutofillFieldKind>("\"unknown\"").is_err());
    }

    #[test]
    fn trusted_psp_payment_iframe_policy_allows_only_strict_2_level_https_card_frames() {
        for psp in DEFAULT_TRUSTED_PAYMENT_IFRAME_HOSTS {
            let mut psp_chain = chain(
                &[
                    "https://shop.example.com/checkout",
                    &format!("https://{psp}/v1/card-element"),
                ],
                false,
                false,
            );
            psp_chain.field_type = AutofillFieldKind::CardNumber;
            assert_eq!(
                verify_card_autofill_target_with_trusted_psp(
                    &psp_chain,
                    "https://shop.example.com",
                    DEFAULT_TRUSTED_PAYMENT_IFRAME_HOSTS,
                ),
                Ok(Some(format!("https://{psp}")))
            );
        }

        // Same-origin main-frame card still returns Ok(None)
        let mut main_card = chain(&["https://shop.example.com/checkout"], true, false);
        main_card.field_type = AutofillFieldKind::CardHolder;
        assert_eq!(
            verify_card_autofill_target_with_trusted_psp(
                &main_card,
                "https://shop.example.com",
                DEFAULT_TRUSTED_PAYMENT_IFRAME_HOSTS,
            ),
            Ok(None)
        );

        // Same-origin non-card nested frame still returns Ok(None)
        let nested_pw = chain(
            &[
                "https://shop.example.com/portal",
                "https://shop.example.com/login",
            ],
            false,
            false,
        );
        assert_eq!(
            verify_card_autofill_target_with_trusted_psp(
                &nested_pw,
                "https://shop.example.com",
                DEFAULT_TRUSTED_PAYMENT_IFRAME_HOSTS,
            ),
            Ok(None)
        );

        // Cross-origin PSP frame is forbidden for non-card (Password / Identity) fields
        let cross_pw = chain(
            &[
                "https://shop.example.com/checkout",
                "https://js.stripe.com/elements",
            ],
            false,
            false,
        );
        assert!(verify_card_autofill_target_with_trusted_psp(
            &cross_pw,
            "https://shop.example.com",
            DEFAULT_TRUSTED_PAYMENT_IFRAME_HOSTS,
        )
        .is_err());

        // Untrusted child host or subdomain spoof is rejected
        let mut untrusted = chain(
            &[
                "https://shop.example.com/checkout",
                "https://evil-js.stripe.com.attacker.test/elements",
            ],
            false,
            false,
        );
        untrusted.field_type = AutofillFieldKind::CardNumber;
        assert!(verify_card_autofill_target_with_trusted_psp(
            &untrusted,
            "https://shop.example.com",
            DEFAULT_TRUSTED_PAYMENT_IFRAME_HOSTS,
        )
        .is_err());

        // Depth >= 3 nested frames rejected even if all frames are trusted
        let mut depth3 = chain(
            &[
                "https://shop.example.com/checkout",
                "https://js.stripe.com/outer",
                "https://checkout.stripe.com/inner",
            ],
            false,
            false,
        );
        depth3.field_type = AutofillFieldKind::CardNumber;
        assert!(verify_card_autofill_target_with_trusted_psp(
            &depth3,
            "https://shop.example.com",
            DEFAULT_TRUSTED_PAYMENT_IFRAME_HOSTS,
        )
        .is_err());

        // Sandboxed opaque, HTTP, userinfo, and merchant mismatch rejected
        let mut opaque = chain(
            &[
                "https://shop.example.com/checkout",
                "https://js.stripe.com/elements",
            ],
            false,
            true,
        );
        opaque.field_type = AutofillFieldKind::CardNumber;
        assert_eq!(
            verify_card_autofill_target_with_trusted_psp(
                &opaque,
                "https://shop.example.com",
                DEFAULT_TRUSTED_PAYMENT_IFRAME_HOSTS,
            ),
            Err(AutofillDecision::DenyOpaqueSandbox)
        );

        let mut http_child = chain(
            &[
                "https://shop.example.com/checkout",
                "http://js.stripe.com/elements",
            ],
            false,
            false,
        );
        http_child.field_type = AutofillFieldKind::CardNumber;
        assert_eq!(
            verify_card_autofill_target_with_trusted_psp(
                &http_child,
                "https://shop.example.com",
                DEFAULT_TRUSTED_PAYMENT_IFRAME_HOSTS,
            ),
            Err(AutofillDecision::DenyInsecureScheme)
        );

        let mut userinfo_child = chain(
            &[
                "https://shop.example.com/checkout",
                "https://user:pass@js.stripe.com/elements",
            ],
            false,
            false,
        );
        userinfo_child.field_type = AutofillFieldKind::CardNumber;
        assert!(verify_card_autofill_target_with_trusted_psp(
            &userinfo_child,
            "https://shop.example.com",
            DEFAULT_TRUSTED_PAYMENT_IFRAME_HOSTS,
        )
        .is_err());

        let mut wrong_merchant = chain(
            &[
                "https://attacker.example/checkout",
                "https://js.stripe.com/elements",
            ],
            false,
            false,
        );
        wrong_merchant.field_type = AutofillFieldKind::CardNumber;
        assert_eq!(
            verify_card_autofill_target_with_trusted_psp(
                &wrong_merchant,
                "https://shop.example.com",
                DEFAULT_TRUSTED_PAYMENT_IFRAME_HOSTS,
            ),
            Err(AutofillDecision::DenyCrossOriginAncestor)
        );
    }
}
