use super::*;

#[test]
fn recast_request_rejects_nil_identity_and_duplicate_child_ids() {
    let request = PrincipalPrepaymentRecastRequest {
        account_sync_id: Uuid::from_u128(1),
        source_allocation_id: Uuid::from_u128(2),
        request_id: Uuid::from_u128(3),
        expected_account_revision: 1,
        expected_schedule_revision: 1,
        effective_installment: 2,
        installment_sync_ids: vec![Uuid::from_u128(4), Uuid::from_u128(4)],
        recorded_at_unix: 1_800_000_000,
    };
    assert!(matches!(
        validate_request(&request),
        Err(EmiRecastServiceError::InvalidInput)
    ));

    let mut request = request;
    request.installment_sync_ids = vec![Uuid::nil()];
    assert!(matches!(
        validate_request(&request),
        Err(EmiRecastServiceError::InvalidInput)
    ));
}

#[test]
fn recast_rate_history_is_derived_only_from_actual_schedule_changes() {
    let terms = kinetib_finance::emi::LoanTerms {
        loan_kind: kinetib_finance::emi::LoanKind::Personal,
        currency_code: *b"INR",
        minor_unit_exponent: 2,
        principal_minor: 100_000,
        annual_rate_bps: 1_200,
        apr_bps: None,
        rate_behavior: kinetib_finance::emi::RateBehavior::Variable,
        benchmark: kinetib_finance::emi::RateBenchmark::UserDefined,
        interest_method: kinetib_finance::emi::InterestMethod::ReducingBalance,
        compounds_per_year: 12,
        tenure_months: 4,
        upfront_fee_minor: 0,
        monthly_fee_minor: 0,
        first_due_epoch_day: 20_000,
    };
    let resets = [RateReset {
        effective_installment: 3,
        annual_rate_bps: 1_500,
    }];
    let schedule = kinetib_finance::emi::build_schedule(&terms, &resets).unwrap();
    let derived = rate_resets_from_schedule(&schedule.installments).unwrap();
    assert_eq!(derived.as_slice(), &resets);
}
