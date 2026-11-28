//! Shared EMI calculation and persistence application boundary.
//!
//! Domain calculations remain pure; storage is selected explicitly by the
//! authenticated kernel session and never falls back between databases.

mod persistence;
mod recast;

pub use recast::{
    recast_after_principal_prepayment, recast_after_principal_prepayment_local,
    EmiRecastServiceError, PrincipalPrepaymentRecastRequest, PrincipalPrepaymentRecastResult,
};

pub use persistence::{
    allocate_payment, allocate_payment_local, assign_budget_commitment,
    assign_budget_commitment_local, confirm_payment_source, confirm_payment_source_local,
    create_account, create_account_local, list_accounts, list_accounts_local, list_installments,
    list_installments_local, list_rate_history, list_rate_history_local,
    planned_commitments_for_budget, planned_commitments_for_budget_local,
    reverse_payment_allocation, reverse_payment_allocation_local, CreatedEmiAccount,
    EmiAccountView, EmiAllocationKind, EmiBudgetCommitment, EmiInstallmentView,
    EmiPaymentAllocation, EmiPaymentReversal, EmiRateHistoryKind, EmiRateHistoryView,
    EmiScheduleSummary, EmiServiceError, NewEmiAccount, PlannedCommitments,
    MAX_EMI_ACCOUNTS_PER_RESPONSE, MAX_EMI_INSTALLMENTS_PER_RESPONSE,
};

pub use kinetib_finance::emi::{
    build_schedule, real_annual_rate_bps, EmiError, Installment, InterestMethod, LoanKind,
    LoanSchedule, LoanTerms, RateBehavior, RateBenchmark, RateReset, MAX_ANNUAL_RATE_BPS,
    MAX_INSTALLMENT_BUFFER_BYTES, MAX_RATE_RESETS, MAX_TENURE_MONTHS,
};
pub use kinetib_finance::emi_insights::{
    assess_emi_impact, Confidence, EmiAssessment, HouseholdSnapshot, SnapshotError,
};
