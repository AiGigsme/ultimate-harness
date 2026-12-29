//! Claims and trust presets, ported from Flywheel `packages/shared/src/domain/claims.ts`.

use crate::company::model::TrustPreset;

pub const CLAIMS: &[&str] = &[
    "api:call",
    "api:discover",
    "company:admin",
    "delegation:agents:create",
    "delegation:tasks:assign",
    "delegation:tasks:create",
    "dependencies:write",
    "discovery:agents:read",
    "discovery:tasks:read",
    "governance:approvals:decide",
    "governance:approvals:request",
    "portability:export",
    "routines:read",
    "routines:write",
    "secrets:metadata:read",
    "secrets:values:read",
    "tools:read",
    "tools:request",
    "tools:use",
    "workspace:control",
    "workspace:read",
];

const STANDARD: &[&str] = &[
    "api:call",
    "delegation:agents:create",
    "delegation:tasks:assign",
    "delegation:tasks:create",
    "dependencies:write",
    "discovery:agents:read",
    "discovery:tasks:read",
    "governance:approvals:request",
    "tools:read",
    "tools:use",
    "workspace:read",
];

pub fn is_claim(value: &str) -> bool {
    CLAIMS.contains(&value)
}

pub fn standard_claims() -> Vec<String> {
    STANDARD.iter().map(|s| s.to_string()).collect()
}

pub fn preset_claims(preset: TrustPreset) -> Vec<String> {
    match preset {
        TrustPreset::Standard => standard_claims(),
        TrustPreset::LowTrustReview => Vec::new(),
    }
}

/// Preset defaults union extras minus revocations, unknown claims dropped, canonical order, no duplicates.
pub fn effective_claims(preset: TrustPreset, extra: &[String], revoked: &[String]) -> Vec<String> {
    let mut granted: Vec<String> = preset_claims(preset);
    for claim in extra {
        if is_claim(claim) && !granted.contains(claim) {
            granted.push(claim.clone());
        }
    }
    granted.retain(|c| !revoked.contains(c));
    CLAIMS
        .iter()
        .filter(|c| granted.iter().any(|g| g == *c))
        .map(|s| s.to_string())
        .collect()
}

/// The key's claims cap the agent's: `["*"]` caps nothing.
pub fn cap_claims(effective: &[String], key_claims: &[String]) -> Vec<String> {
    if key_claims.iter().any(|c| c == "*") {
        return effective.to_vec();
    }
    effective
        .iter()
        .filter(|c| key_claims.contains(c))
        .cloned()
        .collect()
}

pub fn holds_claims(held: &[String], required: &[&str]) -> bool {
    required.iter().all(|r| held.iter().any(|h| h == r))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_preset_cannot_decide_approvals() {
        let claims = standard_claims();
        assert!(claims.iter().any(|c| c == "governance:approvals:request"));
        assert!(!claims.iter().any(|c| c == "governance:approvals:decide"));
        assert!(!claims.iter().any(|c| c == "company:admin"));
    }

    #[test]
    fn low_trust_preset_has_nothing() {
        assert!(preset_claims(TrustPreset::LowTrustReview).is_empty());
    }

    #[test]
    fn effective_adds_and_revokes_in_canonical_order() {
        let claims = effective_claims(
            TrustPreset::Standard,
            &["routines:read".into(), "not:a:claim".into()],
            &["api:call".into()],
        );
        assert!(claims.iter().any(|c| c == "routines:read"));
        assert!(!claims.iter().any(|c| c == "api:call"));
        assert!(!claims.iter().any(|c| c == "not:a:claim"));
        let idx_r = claims.iter().position(|c| c == "routines:read").unwrap();
        let idx_t = claims.iter().position(|c| c == "tools:read").unwrap();
        assert!(idx_r < idx_t);
    }

    #[test]
    fn key_claims_cap_effective_claims() {
        let effective = standard_claims();
        let capped = cap_claims(&effective, &["api:call".into()]);
        assert_eq!(capped, vec!["api:call".to_string()]);
        assert_eq!(cap_claims(&effective, &["*".into()]), effective);
    }
}
