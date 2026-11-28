use super::*;
use crate::emi::persistence::validate_budget_period;

#[test]
fn account_create_fingerprint_is_stable_and_binds_the_complete_request() {
    let input = NewEmiAccount {
        sync_id: Uuid::from_u128(10),
        installment_sync_ids: vec![Uuid::from_u128(11), Uuid::from_u128(12)],
        terms: LoanTerms {
            loan_kind: LoanKind::Personal,
            currency_code: *b"INR",
            minor_unit_exponent: 2,
            principal_minor: 100_000,
            annual_rate_bps: 1_200,
            apr_bps: Some(1_250),
            rate_behavior: RateBehavior::Fixed,
            benchmark: RateBenchmark::None,
            interest_method: InterestMethod::ReducingBalance,
            compounds_per_year: 12,
            tenure_months: 2,
            upfront_fee_minor: 0,
            monthly_fee_minor: 0,
            first_due_epoch_day: 20_000,
        },
        rate_resets: Vec::new(),
    };
    let first = account_request_fingerprint(&input);
    assert_eq!(first, account_request_fingerprint(&input));
    let mut changed = input.clone();
    changed.terms.principal_minor += 1;
    assert_ne!(first, account_request_fingerprint(&changed));
    let mut changed_child = input.clone();
    changed_child.installment_sync_ids[1] = Uuid::from_u128(13);
    assert_ne!(first, account_request_fingerprint(&changed_child));
}

#[test]
fn rate_history_mapping_rejects_unknown_or_out_of_range_stored_values() {
    let id = Uuid::from_u128(1);
    let valid = map_rate_history_fields(id, 1, 1_250, "initial_rate", 10).unwrap();
    assert_eq!(valid.kind, EmiRateHistoryKind::InitialRate);
    assert_eq!(valid.effective_installment, 1);
    assert_eq!(valid.annual_rate_bps, 1_250);

    assert!(matches!(
        map_rate_history_fields(id, 0, 1_250, "initial_rate", 10),
        Err(EmiServiceError::InvalidStoredRecord)
    ));
    assert!(matches!(
        map_rate_history_fields(id, 1, 100_001, "initial_rate", 10),
        Err(EmiServiceError::InvalidStoredRecord)
    ));
    assert!(matches!(
        map_rate_history_fields(id, 1, 1_250, "unexpected", 10),
        Err(EmiServiceError::InvalidStoredRecord)
    ));
}

#[test]
fn installment_page_is_bounded_before_repository_access() {
    let account_id = Uuid::from_u128(2);
    assert!(validate_installment_page(account_id, 0, 64).is_ok());
    assert!(validate_installment_page(account_id, 0, 65).is_err());
    assert!(validate_installment_page(account_id, 601, 1).is_err());
    assert!(validate_installment_page(Uuid::nil(), 0, 1).is_err());
}

#[test]
fn budget_commitment_period_is_validated_without_time_arithmetic_overflow() {
    assert!(validate_budget_period(1, 10, Some(10)).is_ok());
    assert!(validate_budget_period(1, 11, Some(10)).is_err());
    assert!(validate_budget_period(0, 0, None).is_err());
}
