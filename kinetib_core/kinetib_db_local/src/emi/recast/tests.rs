//! SQLite repository tests for transactional EMI recasting.

use super::*;

#[test]
fn authoritative_rate_plan_folds_effective_and_prior_resets() {
    let stored = [
        RateReset {
            effective_installment: 3,
            annual_rate_bps: 1_500,
        },
        RateReset {
            effective_installment: 8,
            annual_rate_bps: 1_800,
        },
    ];
    let proposed = [RateReset {
        effective_installment: 8,
        annual_rate_bps: 1_800,
    }];
    assert!(validate_authoritative_rate_plan(1_200, &stored, 5, 1_500, &proposed).is_ok());
}

#[test]
fn authoritative_rate_plan_rejects_caller_invented_rate_changes() {
    let stored = [RateReset {
        effective_installment: 8,
        annual_rate_bps: 1_800,
    }];
    let invented = [RateReset {
        effective_installment: 9,
        annual_rate_bps: 2_100,
    }];
    assert!(validate_authoritative_rate_plan(1_200, &stored, 5, 1_200, &invented).is_err());
}

#[tokio::test]
async fn sqlite_recast_is_atomic_idempotent_and_preserves_budget_spending() {
    use crate::budgets;
    use crate::emi::{
        allocate_payment, assign_budget_commitment, confirm_payment_source,
        create_account_with_schedule, list_installments, planned_commitments_for_budget,
        reverse_payment_allocation, AllocationKind,
    };
    use crate::transactions::{self, NewTransaction};
    use crate::LocalDbContext;
    use kinetib_finance::emi::{
        build_schedule, InterestMethod, LoanKind, LoanTerms, RateBehavior, RateBenchmark,
    };
    use kinetib_finance::emi_recast::build_principal_prepayment_recast;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_path() -> std::path::PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        std::env::temp_dir().join(format!("kinetib-emi-recast-{nonce}.sqlite3"))
    }

    let path = temp_path();
    let db = LocalDbContext::connect(&path)
        .await
        .expect("connect temporary LocalOnly database");
    let now = 1_728_000_000_i64;
    let due_day = 20_000_i64;
    let terms = LoanTerms {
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
        tenure_months: 3,
        upfront_fee_minor: 0,
        monthly_fee_minor: 0,
        first_due_epoch_day: due_day,
    };
    let initial_schedule = build_schedule(&terms, &[]).expect("build initial schedule");
    let initial_installment_ids = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    let account_sync_id = Uuid::new_v4();
    let create_hash = [0x31_u8; 32];
    let user_email = format!("emi-recast-{}@example.test", Uuid::new_v4());
    let user_id = db
        .create_user(&user_email, "test-hash", now)
        .await
        .expect("create LocalOnly user");

    let budget =
        budgets::create_budget(&db, user_id, "Overall", 1_000_000, now - 86_400, None, now)
            .await
            .expect("create test budget");
    let account = create_account_with_schedule(
        &db,
        user_id,
        account_sync_id,
        &create_hash,
        &terms,
        &[],
        &initial_installment_ids,
        &initial_schedule.installments,
        now,
    )
    .await
    .expect("persist initial EMI schedule");
    assert_eq!(account.revision, 1);
    assert_eq!(account.schedule_revision, 1);
    let original_installments = list_installments(&db, user_id, account_sync_id, 0, 64)
        .await
        .expect("read initial installments");
    assert_eq!(original_installments.len(), 3);

    for installment in original_installments
        .iter()
        .filter(|row| row.installment_number >= 2)
    {
        assign_budget_commitment(
            &db,
            user_id,
            account_sync_id,
            installment.sync_id,
            budget.id,
            "INR",
            2,
            None,
            now + 1,
        )
        .await
        .expect("assign original future installment to budget");
    }

    // Record a partial installment payment, then reverse part of its principal.
    // Both entries remain immutable and are included in the eventual recast basis.
    let installment_payment = transactions::create_transaction(
        &db,
        user_id,
        NewTransaction {
            name: "Partial EMI payment".into(),
            price: -55.0,
            description: "Explicitly selected EMI expense".into(),
            datetime_unix_seconds: now,
            category: "loan".into(),
            is_recurring: false,
            recurring_frequency: None,
        },
    )
    .await
    .expect("create partial-payment transaction");
    confirm_payment_source(
        &db,
        user_id,
        installment_payment.sync_id,
        "INR",
        2,
        5_500,
        now + 2,
    )
    .await
    .expect("confirm partial-payment source");
    let installment_allocation_id = Uuid::new_v4();
    allocate_payment(
        &db,
        user_id,
        installment_allocation_id,
        account_sync_id,
        Some(original_installments[0].sync_id),
        installment_payment.sync_id,
        AllocationKind::Installment,
        1,
        5_500,
        5_000,
        500,
        0,
        now + 3,
    )
    .await
    .expect("allocate partial installment payment");
    reverse_payment_allocation(
        &db,
        user_id,
        Uuid::new_v4(),
        installment_allocation_id,
        1_000,
        1_000,
        0,
        0,
        "Correct partial principal allocation",
        now + 4,
    )
    .await
    .expect("reverse part of principal allocation");

    // The separate principal-only transaction is the audited prepayment event.
    let prepayment_transaction = transactions::create_transaction(
        &db,
        user_id,
        NewTransaction {
            name: "Principal prepayment".into(),
            price: -100.0,
            description: "Explicitly selected principal prepayment".into(),
            datetime_unix_seconds: now,
            category: "loan".into(),
            is_recurring: false,
            recurring_frequency: None,
        },
    )
    .await
    .expect("create principal-prepayment transaction");
    confirm_payment_source(
        &db,
        user_id,
        prepayment_transaction.sync_id,
        "INR",
        2,
        10_000,
        now + 5,
    )
    .await
    .expect("confirm principal-prepayment source");
    let prepayment_allocation_id = Uuid::new_v4();
    allocate_payment(
        &db,
        user_id,
        prepayment_allocation_id,
        account_sync_id,
        None,
        prepayment_transaction.sync_id,
        AllocationKind::PrincipalPrepayment,
        2,
        10_000,
        10_000,
        0,
        0,
        now + 6,
    )
    .await
    .expect("allocate principal prepayment");

    let context = load_recast_context(&db, user_id, account_sync_id, 2)
        .await
        .expect("load transactionally current recast context");
    assert_eq!(context.outstanding_principal_minor, 86_000);
    assert_eq!(context.account.schedule_revision, 1);
    let recast = build_principal_prepayment_recast(
        &terms,
        &context.rate_resets,
        context.outstanding_principal_minor,
        2,
        context.first_due_epoch_day,
    )
    .expect("build replacement schedule from confirmed principal");
    assert_eq!(recast.schedule.installments.len(), 2);
    assert_eq!(recast.schedule.installments[0].number, 2);

    // Force a failure after revision/basis rows have been written but before
    // replacement completion: reusing an old installment UUID violates the
    // immutable installment identity constraint. The transaction must roll back.
    let bad_installment_ids = [original_installments[1].sync_id, Uuid::new_v4()];
    let rollback_hash = [0xA1_u8; 32];
    let rollback_write = ScheduleRecastWrite {
        account_sync_id,
        request_id: Uuid::new_v4(),
        request_hash: &rollback_hash,
        source_allocation_id: prepayment_allocation_id,
        expected_account_revision: context.account.revision,
        expected_schedule_revision: context.account.schedule_revision,
        effective_installment: 2,
        principal_basis_minor: context.outstanding_principal_minor,
        first_due_epoch_day: context.first_due_epoch_day,
        rate_resets: &context.rate_resets,
        installment_sync_ids: &bad_installment_ids,
        installments: &recast.schedule.installments,
        now_unix: now + 7,
    };
    assert!(
        replace_schedule_after_prepayment(&db, user_id, rollback_write)
            .await
            .is_err()
    );
    let after_failed_write = crate::emi::list_accounts(&db, user_id)
        .await
        .expect("read accounts after forced rollback");
    assert_eq!(after_failed_write[0].schedule_revision, 1);
    assert_eq!(
        list_installments(&db, user_id, account_sync_id, 0, 64)
            .await
            .expect("read installments after forced rollback")
            .len(),
        3,
        "failed replacement must leave the original active schedule intact"
    );

    let replacement_installment_ids = [Uuid::new_v4(), Uuid::new_v4()];
    let request_id = Uuid::new_v4();
    let request_hash = [0xAB_u8; 32];
    let write = ScheduleRecastWrite {
        account_sync_id,
        request_id,
        request_hash: &request_hash,
        source_allocation_id: prepayment_allocation_id,
        expected_account_revision: context.account.revision,
        expected_schedule_revision: context.account.schedule_revision,
        effective_installment: 2,
        principal_basis_minor: context.outstanding_principal_minor,
        first_due_epoch_day: context.first_due_epoch_day,
        rate_resets: &context.rate_resets,
        installment_sync_ids: &replacement_installment_ids,
        installments: &recast.schedule.installments,
        now_unix: now + 8,
    };
    let updated = replace_schedule_after_prepayment(&db, user_id, write)
        .await
        .expect("replace future schedule atomically");
    assert_eq!(updated.schedule_revision, 2);
    assert_eq!(updated.revision, context.account.revision + 1);

    // A lost response followed by an exact retry returns the committed revision
    // without writing another schedule. The same request ID with a changed hash
    // is rejected, and a new stale-revision request cannot overwrite the result.
    let replayed = replace_schedule_after_prepayment(&db, user_id, write)
        .await
        .expect("exact schedule-replacement replay");
    assert_eq!(replayed.revision, updated.revision);
    assert_eq!(replayed.schedule_revision, updated.schedule_revision);

    let changed_hash = [0xAC_u8; 32];
    let mut changed_request = write;
    changed_request.request_hash = &changed_hash;
    assert!(
        replace_schedule_after_prepayment(&db, user_id, changed_request)
            .await
            .is_err()
    );

    let stale_write = ScheduleRecastWrite {
        request_id: Uuid::new_v4(),
        ..write
    };
    assert!(replace_schedule_after_prepayment(&db, user_id, stale_write)
        .await
        .is_err());

    let active_installments = list_installments(&db, user_id, account_sync_id, 0, 64)
        .await
        .expect("read active installments after recast");
    assert_eq!(active_installments.len(), 3);
    assert_eq!(active_installments[0].installment_number, 1);
    assert_eq!(active_installments[1].installment_number, 2);
    assert_eq!(active_installments[2].installment_number, 3);
    assert_eq!(active_installments[1].schedule_revision, 2);
    assert_eq!(active_installments[2].schedule_revision, 2);
    assert_eq!(
        active_installments[1].sync_id,
        replacement_installment_ids[0]
    );
    assert_eq!(
        active_installments[2].sync_id,
        replacement_installment_ids[1]
    );

    // Replaying the original allocation after schedule replacement must succeed
    // despite the account revision advancing. Reusing the allocation ID with a
    // different payload must fail closed.
    allocate_payment(
        &db,
        user_id,
        prepayment_allocation_id,
        account_sync_id,
        None,
        prepayment_transaction.sync_id,
        AllocationKind::PrincipalPrepayment,
        2,
        10_000,
        10_000,
        0,
        0,
        now + 6,
    )
    .await
    .expect("exact prepayment allocation replay after recast");
    assert!(allocate_payment(
        &db,
        user_id,
        prepayment_allocation_id,
        account_sync_id,
        None,
        prepayment_transaction.sync_id,
        AllocationKind::PrincipalPrepayment,
        2,
        9_999,
        9_999,
        0,
        0,
        now + 6,
    )
    .await
    .is_err());

    // Captured principal cannot be reversed out from under the new schedule;
    // interest-only reversal remains independent and auditable.
    assert!(reverse_payment_allocation(
        &db,
        user_id,
        Uuid::new_v4(),
        prepayment_allocation_id,
        1_000,
        1_000,
        0,
        0,
        "Attempt to invalidate recast principal basis",
        now + 9,
    )
    .await
    .is_err());
    reverse_payment_allocation(
        &db,
        user_id,
        Uuid::new_v4(),
        installment_allocation_id,
        500,
        0,
        500,
        0,
        "Interest-only correction after recast",
        now + 10,
    )
    .await
    .expect("interest-only reversal after recast");

    let stale_assignment = assign_budget_commitment(
        &db,
        user_id,
        account_sync_id,
        original_installments[1].sync_id,
        budget.id,
        "INR",
        2,
        None,
        now + 11,
    )
    .await;
    assert!(stale_assignment.is_err());

    let expected_planned = recast
        .schedule
        .installments
        .iter()
        .try_fold(0_i64, |total, row| total.checked_add(row.total_due_minor))
        .expect("bounded recast total");
    let (planned, currency, exponent) =
        planned_commitments_for_budget(&db, user_id, budget.id, now - 86_400, None)
            .await
            .expect("read remapped budget commitments");
    assert_eq!(planned, expected_planned);
    assert_eq!(currency.as_deref(), Some("INR"));
    assert_eq!(exponent, Some(2));

    let budget_rows = budgets::list_budgets(&db, user_id)
        .await
        .expect("read budget projection");
    assert_eq!(budget_rows.len(), 1);
    assert_eq!(budget_rows[0].spent_minor_units, 15_500);
    assert_eq!(
        budget_rows[0].planned_commitment_minor_units,
        expected_planned
    );

    drop(db);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension("sqlite3-wal"));
    let _ = std::fs::remove_file(path.with_extension("sqlite3-shm"));
}
