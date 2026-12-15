//! Host-side payment checkout & single-card autofill gate evaluator for `naru-cef`.
//!
//! Uses only `std`, `serde_json`, and `url` (zero `serde` derive or `unicode-properties`
//! dependencies). Evaluates strict HTTPS origin integrity, main-frame / ancestor chain
//! isolation, merchant allowlist, currency, checked amount/daily/monthly bounds, and
//! the 1-card-only policy guard before allowing any payment checkout approval prompt.

use serde_json::{json, Value};
use url::Url;

pub const MAX_PAYMENT_CARDS: usize = 1;
pub const MAX_ORIGIN_BYTES: usize = 256;
pub const MAX_MERCHANT_ALLOWLIST: usize = 32;
pub const MAX_CHECKOUT_ID_BYTES: usize = 64;
pub const MAX_CARD_LABEL_CHARS: usize = 64;
pub const MAX_PAYMENT_REQUEST_BYTES: usize = 16 * 1024;
pub const MAX_FRAME_ANCESTORS: usize = 32;

const FORBIDDEN_SECRET_KEYS: &[&str] = &[
    "pan",
    "card_number",
    "cardnumber",
    "cvv",
    "cvc",
    "cvv2",
    "security_code",
    "securitycode",
    "pin",
    "track1",
    "track2",
];

/// Inline Unicode Format / BiDi character classifier (matches `TASK_SPEC_V110_ADDENDUM` §2).
pub fn is_bidi_or_format_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{061C}'
            | '\u{180E}'
    )
}

/// Returns `true` if `text` contains any ASCII control character or Unicode BiDi/Format character.
pub fn has_control_or_bidi(text: &str) -> bool {
    text.chars()
        .any(|ch| ch.is_control() || is_bidi_or_format_char(ch))
}

/// Strips ASCII control characters and BiDi/Format characters from `text` before bounding to `max_chars`.
pub fn sanitize_display_text(text: &str, max_chars: usize) -> String {
    text.chars()
        .filter(|&ch| !ch.is_control() && !is_bidi_or_format_char(ch))
        .take(max_chars)
        .collect()
}

fn count_ascii_digits(text: &str) -> usize {
    text.bytes().filter(u8::is_ascii_digit).count()
}

fn is_valid_identifier(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= MAX_CHECKOUT_ID_BYTES
        && count_ascii_digits(raw) < 13
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Validates and normalizes an ISO 4217 3-letter uppercase currency code (`[A-Z]{3}`).
pub fn validate_currency_code(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.len() != 3 || !trimmed.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err("invalid_currency");
    }
    Ok(trimmed.to_owned())
}

/// Canonicalizes a strict `https://` origin. Rejects `http://`, opaque `"null"`/`"://"`,
/// port `0`, embedded credentials (`user:pass@`), control/BiDi characters, and empty hosts.
pub fn canonicalize_https_origin(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_ORIGIN_BYTES
        || has_control_or_bidi(trimmed)
        || trimmed.eq_ignore_ascii_case("null")
        || trimmed == "://"
    {
        return Err("invalid_origin");
    }
    let parsed = Url::parse(trimmed).map_err(|_| "invalid_origin")?;
    if parsed.scheme() != "https" {
        return Err("insecure_origin_scheme");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("origin_has_credentials");
    }
    let Some(host) = parsed.host_str().filter(|h| !h.is_empty()) else {
        return Err("missing_origin_host");
    };
    let host_lower = host.to_ascii_lowercase();
    match parsed.port() {
        Some(0) => Err("invalid_origin"),
        Some(port) if port != 443 => Ok(format!("https://{host_lower}:{port}")),
        _ => Ok(format!("https://{host_lower}")),
    }
}

/// Host-side non-secret snapshot of a registered payment card policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaymentCardSnapshot {
    pub card_id: String,
    pub label: String,
    pub last4: String,
    pub exp_month: u8,
    pub exp_year: u16,
    pub currency: String,
    pub per_tx_limit_minor: u64,
    pub daily_limit_minor: Option<u64>,
    pub monthly_limit_minor: u64,
    pub daily_spent_minor: u64,
    pub monthly_spent_minor: u64,
    pub allowed_merchants: Vec<String>,
    pub enabled: bool,
}

/// Host-verified checkout context constructed from CEF frame state and policy request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaymentCheckoutContext {
    pub checkout_id: String,
    pub card_id: String,
    pub page_origin: String,
    pub frame_ancestors_top_to_target: Vec<String>,
    pub target_is_main_frame: bool,
    pub target_sandboxed_opaque: bool,
    pub amount_minor: u64,
    pub currency: String,
    pub user_activation_trusted: bool,
    pub is_off_the_record: bool,
}

/// Payment checkout gate decision. Intentionally has NO `AutoApprove` / `Allow` variant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaymentGuardDecision {
    RequireExplicitUserApproval {
        checkout_id: String,
        card_id: String,
        card_label: String,
        last4: String,
        merchant_origin: String,
        amount_minor: u64,
        currency: String,
        remaining_monthly_minor: u64,
    },
    Deny {
        code: &'static str,
        reason: String,
    },
}

/// Parses a checkout evaluation JSON request body without `serde` derives,
/// rejecting unknown fields and any forbidden PAN/CVC keys.
pub fn parse_checkout_context_json(
    body: &[u8],
    host_page_origin: &str,
    frame_ancestors_top_to_target: Vec<String>,
    target_is_main_frame: bool,
    target_sandboxed_opaque: bool,
    user_activation_trusted: bool,
    is_off_the_record: bool,
) -> Result<PaymentCheckoutContext, String> {
    if body.len() > MAX_PAYMENT_REQUEST_BYTES {
        return Err("결제 게이트 요청 크기가 허용 상한을 초과했습니다.".to_owned());
    }
    let val: Value = serde_json::from_slice(body)
        .map_err(|_| "결제 게이트 JSON 요청을 해석하지 못했습니다.".to_owned())?;
    let Some(obj) = val.as_object() else {
        return Err("결제 게이트 요청은 JSON 객체여야 합니다.".to_owned());
    };

    for key in obj.keys() {
        let lower = key.to_ascii_lowercase();
        if FORBIDDEN_SECRET_KEYS.contains(&lower.as_str()) {
            return Err(format!("민감한 카드 정보 필드({key})는 허용되지 않습니다."));
        }
        if !matches!(
            key.as_str(),
            "checkout_id" | "card_id" | "amount_minor" | "currency"
        ) {
            return Err(format!("알 수 없는 결제 게이트 필드입니다: {key}"));
        }
    }

    let Some(checkout_id) = obj.get("checkout_id").and_then(Value::as_str) else {
        return Err("checkout_id 문자열이 필요합니다.".to_owned());
    };
    let Some(card_id) = obj.get("card_id").and_then(Value::as_str) else {
        return Err("card_id 문자열이 필요합니다.".to_owned());
    };
    let Some(amount_minor) = obj.get("amount_minor").and_then(Value::as_u64) else {
        return Err("amount_minor 양의 정수가 필요합니다.".to_owned());
    };
    let Some(currency) = obj.get("currency").and_then(Value::as_str) else {
        return Err("currency 문자열이 필요합니다.".to_owned());
    };

    Ok(PaymentCheckoutContext {
        checkout_id: checkout_id.to_owned(),
        card_id: card_id.to_owned(),
        page_origin: host_page_origin.to_owned(),
        frame_ancestors_top_to_target,
        target_is_main_frame,
        target_sandboxed_opaque,
        amount_minor,
        currency: currency.to_owned(),
        user_activation_trusted,
        is_off_the_record,
    })
}

fn validate_card_snapshot(card: &PaymentCardSnapshot) -> Result<(), (&'static str, &'static str)> {
    if !is_valid_identifier(&card.card_id) {
        return Err(("invalid_card_id", "카드 식별자 형식이 올바르지 않습니다."));
    }
    let label = card.label.trim();
    if label.is_empty()
        || label.chars().count() > MAX_CARD_LABEL_CHARS
        || has_control_or_bidi(label)
        || count_ascii_digits(label) >= 13
    {
        return Err(("invalid_card_label", "카드 별칭 정책 검사를 통과하지 못했습니다."));
    }
    if card.last4.len() != 4 || !card.last4.bytes().all(|b| b.is_ascii_digit()) {
        return Err(("invalid_card_last4", "카드 last4 형식이 올바르지 않습니다."));
    }
    if !(1..=12).contains(&card.exp_month) || !(2025..=2099).contains(&card.exp_year) {
        return Err(("invalid_card_expiry", "카드 유효기간 형식이 올바르지 않습니다."));
    }
    if validate_currency_code(&card.currency).is_err() {
        return Err(("invalid_card_currency", "카드 통화 코드 형식이 올바르지 않습니다."));
    }
    if card.per_tx_limit_minor == 0 || card.monthly_limit_minor < card.per_tx_limit_minor {
        return Err(("invalid_card_limits", "카드 한도 설정이 올바르지 않습니다."));
    }
    if let Some(daily) = card.daily_limit_minor {
        if daily < card.per_tx_limit_minor || daily > card.monthly_limit_minor {
            return Err(("invalid_card_limits", "카드 일간 한도 설정이 올바르지 않습니다."));
        }
    }
    if card.allowed_merchants.len() > MAX_MERCHANT_ALLOWLIST {
        return Err(("merchant_allowlist_too_large", "허용 가맹점 목록이 상한을 초과했습니다."));
    }
    Ok(())
}

/// Evaluates all host-side security boundaries before permitting a payment checkout
/// confirmation prompt or payment autofill flow (without external replay/ledger state).
#[cfg(test)]
pub fn evaluate_payment_checkout_gate(
    cards: &[PaymentCardSnapshot],
    ctx: &PaymentCheckoutContext,
    now_year: i32,
    now_month: u8,
) -> PaymentGuardDecision {
    evaluate_payment_checkout_gate_with_ledger(cards, ctx, &[], 0, now_year, now_month)
}

/// Evaluates all host-side security boundaries plus replay (`seen_checkout_ids`) and ledger-capacity
/// (`ledger_entries_len`) checks before permitting a payment checkout approval prompt.
pub fn evaluate_payment_checkout_gate_with_ledger(
    cards: &[PaymentCardSnapshot],
    ctx: &PaymentCheckoutContext,
    seen_checkout_ids: &[String],
    ledger_entries_len: usize,
    now_year: i32,
    now_month: u8,
) -> PaymentGuardDecision {
    let deny = |code: &'static str, reason: &str| PaymentGuardDecision::Deny {
        code,
        reason: reason.to_owned(),
    };

    if ctx.is_off_the_record {
        return deny(
            "off_the_record_restricted",
            "시크릿(OTR) 탭에서는 결제 정책 및 결제 자동 채우기를 사용할 수 없습니다.",
        );
    }
    if !ctx.user_activation_trusted {
        return deny(
            "untrusted_user_activation",
            "신뢰된 사용자 클릭 활성화 없이 결제를 시작할 수 없습니다.",
        );
    }
    if cards.len() > MAX_PAYMENT_CARDS {
        return deny(
            "single_card_policy_violation",
            "1카드 전용 정책 위반: 2개 이상의 카드가 감지되어 차단되었습니다.",
        );
    }
    if cards.is_empty() {
        return deny("no_card_registered", "등록된 결제 카드가 없습니다.");
    }
    if ctx.target_sandboxed_opaque || !ctx.target_is_main_frame {
        return deny(
            "frame_not_main_or_opaque",
            "불투명 샌드박스 또는 하위 iframe에서는 결제 게이트를 통과할 수 없습니다.",
        );
    }
    if !is_valid_identifier(&ctx.checkout_id) {
        return deny("invalid_checkout_id", "checkout_id 형식이 올바르지 않습니다.");
    }
    if !is_valid_identifier(&ctx.card_id) {
        return deny("invalid_card_id", "card_id 형식이 올바르지 않습니다.");
    }
    if seen_checkout_ids.iter().any(|id| id == &ctx.checkout_id) {
        return deny("duplicate_checkout", "이미 처리된 checkout_id입니다.");
    }
    if ledger_entries_len >= 512 || seen_checkout_ids.len() >= 512 {
        return deny(
            "ledger_full",
            "결제 원장 기록이 최대 보관 한도(512)에 도달해 먼저 원장 정리가 필요합니다.",
        );
    }
    if ctx.amount_minor == 0 {
        return deny("invalid_amount", "결제 금액은 0보다 커야 합니다.");
    }
    let currency = match validate_currency_code(&ctx.currency) {
        Ok(c) => c,
        Err(code) => return deny(code, "결제 통화 코드는 ISO 4217 대문자 3자리여야 합니다."),
    };
    let canonical_origin = match canonicalize_https_origin(&ctx.page_origin) {
        Ok(origin) => origin,
        Err(code) => {
            return deny(
                code,
                "결제 페이지는 반드시 유효한 https:// 오리진이어야 합니다.",
            );
        }
    };

    if ctx.frame_ancestors_top_to_target.len() > MAX_FRAME_ANCESTORS {
        return deny("frame_chain_too_deep", "프레임 조상 체인 깊이가 상한을 초과했습니다.");
    }
    if ctx.frame_ancestors_top_to_target.is_empty() {
        return deny(
            "empty_frame_chain",
            "검증된 메인 프레임 오리진 체인이 비어 있습니다.",
        );
    }
    for ancestor in &ctx.frame_ancestors_top_to_target {
        match canonicalize_https_origin(ancestor) {
            Ok(anc_origin) if anc_origin == canonical_origin => {}
            _ => {
                return deny(
                    "cross_origin_or_insecure_ancestor",
                    "프레임 조상 체인에 교차 오리진 또는 비보안 오리진이 포함되어 있습니다.",
                );
            }
        }
    }
    if ctx.frame_ancestors_top_to_target.len() != 1 {
        return deny(
            "nested_frame_restricted",
            "중첩 프레임에서는 결제 게이트를 통과할 수 없습니다.",
        );
    }

    let Some(card) = cards.iter().find(|c| c.card_id == ctx.card_id) else {
        return deny("card_not_found", "요청한 결제 카드를 찾을 수 없습니다.");
    };
    if let Err((code, reason)) = validate_card_snapshot(card) {
        return deny(code, reason);
    }
    if !card.enabled {
        return deny("card_disabled", "비활성화된 결제 카드입니다.");
    }
    if !(1..=12).contains(&now_month) {
        return deny("invalid_clock", "현재 월 값이 올바르지 않습니다.");
    }
    if (i32::from(card.exp_year), card.exp_month) < (now_year, now_month) {
        return deny("card_expired", "만료된 결제 카드입니다.");
    }
    if card.currency != currency {
        return deny("currency_mismatch", "카드 통화와 결제 통화가 일치하지 않습니다.");
    }

    let merchant_allowed = card.allowed_merchants.iter().any(|allowed| {
        canonicalize_https_origin(allowed).is_ok_and(|canon| canon == canonical_origin)
    });
    if !merchant_allowed {
        return deny(
            "merchant_not_allowed",
            "현재 결제 페이지 오리진이 카드의 허용 가맹점 목록에 없습니다.",
        );
    }

    if ctx.amount_minor > card.per_tx_limit_minor {
        return deny("per_tx_limit_exceeded", "1회 결제 한도를 초과했습니다.");
    }
    if let Some(daily_limit) = card.daily_limit_minor {
        let Some(next_daily) = card.daily_spent_minor.checked_add(ctx.amount_minor) else {
            return deny("daily_limit_overflow", "일간 결제 누계가 오버플로되었습니다.");
        };
        if next_daily > daily_limit {
            return deny("daily_limit_exceeded", "일간 결제 한도를 초과했습니다.");
        }
    }
    let Some(next_monthly) = card.monthly_spent_minor.checked_add(ctx.amount_minor) else {
        return deny("monthly_limit_overflow", "월간 결제 누계가 오버플로되었습니다.");
    };
    if next_monthly > card.monthly_limit_minor {
        return deny("monthly_limit_exceeded", "월간 결제 한도를 초과했습니다.");
    }

    let remaining_monthly_minor = card.monthly_limit_minor.saturating_sub(next_monthly);
    PaymentGuardDecision::RequireExplicitUserApproval {
        checkout_id: ctx.checkout_id.clone(),
        card_id: card.card_id.clone(),
        card_label: sanitize_display_text(card.label.trim(), MAX_CARD_LABEL_CHARS),
        last4: card.last4.clone(),
        merchant_origin: canonical_origin,
        amount_minor: ctx.amount_minor,
        currency,
        remaining_monthly_minor,
    }
}

/// Serializes [`PaymentGuardDecision`] to a JSON [`Value`] without requiring `serde` derives.
pub fn decision_to_json(decision: &PaymentGuardDecision) -> Value {
    match decision {
        PaymentGuardDecision::RequireExplicitUserApproval {
            checkout_id,
            card_id,
            card_label,
            last4,
            merchant_origin,
            amount_minor,
            currency,
            remaining_monthly_minor,
        } => json!({
            "decision": "require_explicit_user_approval",
            "checkoutId": checkout_id,
            "cardId": card_id,
            "cardLabel": card_label,
            "last4": last4,
            "merchantOrigin": merchant_origin,
            "amountMinor": amount_minor,
            "currency": currency,
            "remainingMonthlyMinor": remaining_monthly_minor,
        }),
        PaymentGuardDecision::Deny { code, reason } => json!({
            "decision": "deny",
            "code": code,
            "reason": reason,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_card() -> PaymentCardSnapshot {
        PaymentCardSnapshot {
            card_id: "primary".to_owned(),
            label: "Naru Visa".to_owned(),
            last4: "4242".to_owned(),
            exp_month: 12,
            exp_year: 2028,
            currency: "KRW".to_owned(),
            per_tx_limit_minor: 100_000,
            daily_limit_minor: Some(150_000),
            monthly_limit_minor: 500_000,
            daily_spent_minor: 20_000,
            monthly_spent_minor: 100_000,
            allowed_merchants: vec!["https://shop.example.com".to_owned()],
            enabled: true,
        }
    }

    fn sample_ctx() -> PaymentCheckoutContext {
        PaymentCheckoutContext {
            checkout_id: "chk-101".to_owned(),
            card_id: "primary".to_owned(),
            page_origin: "https://shop.example.com:443".to_owned(),
            frame_ancestors_top_to_target: vec!["https://shop.example.com".to_owned()],
            target_is_main_frame: true,
            target_sandboxed_opaque: false,
            amount_minor: 50_000,
            currency: "KRW".to_owned(),
            user_activation_trusted: true,
            is_off_the_record: false,
        }
    }

    #[test]
    fn happy_path_requires_explicit_user_approval_with_remaining_budget() {
        let decision = evaluate_payment_checkout_gate(&[sample_card()], &sample_ctx(), 2026, 11);
        assert_eq!(
            decision,
            PaymentGuardDecision::RequireExplicitUserApproval {
                checkout_id: "chk-101".to_owned(),
                card_id: "primary".to_owned(),
                card_label: "Naru Visa".to_owned(),
                last4: "4242".to_owned(),
                merchant_origin: "https://shop.example.com".to_owned(),
                amount_minor: 50_000,
                currency: "KRW".to_owned(),
                remaining_monthly_minor: 350_000,
            }
        );
        let json_val = decision_to_json(&decision);
        assert_eq!(json_val["decision"], "require_explicit_user_approval");
        assert_eq!(json_val["remainingMonthlyMinor"], 350_000);
    }

    #[test]
    fn rejects_http_bidi_userinfo_and_opaque_origins() {
        for bad in [
            "http://shop.example.com",
            "https://user:pass@shop.example.com",
            "https://shop.example.com\u{202E}",
            "null",
            "://",
            "javascript:alert(1)",
            "file:///C:/checkout.html",
        ] {
            assert!(canonicalize_https_origin(bad).is_err(), "origin={bad}");
        }
    }

    #[test]
    fn enforces_single_card_limit_and_frame_isolation_and_spend_limits() {
        // 2 cards -> single_card_policy_violation
        let mut second = sample_card();
        second.card_id = "secondary".to_owned();
        let d = evaluate_payment_checkout_gate(&[sample_card(), second], &sample_ctx(), 2026, 11);
        assert!(matches!(
            d,
            PaymentGuardDecision::Deny {
                code: "single_card_policy_violation",
                ..
            }
        ));

        // OTR tab -> denied
        let mut otr = sample_ctx();
        otr.is_off_the_record = true;
        assert!(matches!(
            evaluate_payment_checkout_gate(&[sample_card()], &otr, 2026, 11),
            PaymentGuardDecision::Deny {
                code: "off_the_record_restricted",
                ..
            }
        ));

        // Untrusted activation -> denied
        let mut untrusted = sample_ctx();
        untrusted.user_activation_trusted = false;
        assert!(matches!(
            evaluate_payment_checkout_gate(&[sample_card()], &untrusted, 2026, 11),
            PaymentGuardDecision::Deny {
                code: "untrusted_user_activation",
                ..
            }
        ));

        // Cross-origin ancestor -> denied
        let mut framed = sample_ctx();
        framed.frame_ancestors_top_to_target = vec![
            "https://evil.example.net".to_owned(),
            "https://shop.example.com".to_owned(),
        ];
        assert!(matches!(
            evaluate_payment_checkout_gate(&[sample_card()], &framed, 2026, 11),
            PaymentGuardDecision::Deny {
                code: "cross_origin_or_insecure_ancestor",
                ..
            }
        ));

        // Monthly overflow -> denied
        let mut high_spent = sample_card();
        high_spent.monthly_spent_minor = u64::MAX - 10;
        assert!(matches!(
            evaluate_payment_checkout_gate(&[high_spent], &sample_ctx(), 2026, 11),
            PaymentGuardDecision::Deny {
                code: "monthly_limit_overflow",
                ..
            }
        ));
    }

    #[test]
    fn json_parser_blocks_pan_and_cvv_fields() {
        let bad = br#"{"checkout_id":"c1","card_id":"primary","amount_minor":100,"currency":"KRW","cvv":"123"}"#;
        let err = parse_checkout_context_json(
            bad,
            "https://shop.example.com",
            vec![],
            true,
            false,
            true,
            false,
        )
        .unwrap_err();
        assert!(err.contains("cvv"));
    }

    #[test]
    fn inline_bidi_classifier_detects_format_and_bidi_override_chars() {
        assert!(is_bidi_or_format_char('\u{202E}'));
        assert!(is_bidi_or_format_char('\u{200B}'));
        assert!(is_bidi_or_format_char('\u{FEFF}'));
        assert!(is_bidi_or_format_char('\u{061C}'));
        assert!(!is_bidi_or_format_char('A'));
        assert!(!is_bidi_or_format_char('가'));
    }

    #[test]
    fn enforces_non_empty_main_chain_port0_pan_ids_and_ledger_gates() {
        assert!(canonicalize_https_origin("https://shop.example.com:0").is_err());

        // Empty ancestor chain must fail closed.
        let mut empty_chain = sample_ctx();
        empty_chain.frame_ancestors_top_to_target = vec![];
        assert!(matches!(
            evaluate_payment_checkout_gate(&[sample_card()], &empty_chain, 2026, 11),
            PaymentGuardDecision::Deny {
                code: "empty_frame_chain",
                ..
            }
        ));

        // Nested frame chain (>1 even if same-origin) is rejected under main-frame-only rule.
        let mut nested = sample_ctx();
        nested.frame_ancestors_top_to_target = vec![
            "https://shop.example.com".to_owned(),
            "https://shop.example.com".to_owned(),
        ];
        assert!(matches!(
            evaluate_payment_checkout_gate(&[sample_card()], &nested, 2026, 11),
            PaymentGuardDecision::Deny {
                code: "nested_frame_restricted",
                ..
            }
        ));

        // 13+ digit identifier rejected.
        let mut pan_id = sample_ctx();
        pan_id.checkout_id = "chk_4111111111111111".to_owned();
        assert!(matches!(
            evaluate_payment_checkout_gate(&[sample_card()], &pan_id, 2026, 11),
            PaymentGuardDecision::Deny {
                code: "invalid_checkout_id",
                ..
            }
        ));

        // Replay & ledger-full checks reject at gate.
        let seen = vec!["chk-101".to_owned()];
        assert!(matches!(
            evaluate_payment_checkout_gate_with_ledger(&[sample_card()], &sample_ctx(), &seen, 1, 2026, 11),
            PaymentGuardDecision::Deny {
                code: "duplicate_checkout",
                ..
            }
        ));
        assert!(matches!(
            evaluate_payment_checkout_gate_with_ledger(&[sample_card()], &sample_ctx(), &[], 512, 2026, 11),
            PaymentGuardDecision::Deny {
                code: "ledger_full",
                ..
            }
        ));
    }
}
