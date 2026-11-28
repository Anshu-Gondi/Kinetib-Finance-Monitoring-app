//! EMI presentation callbacks.
//!
//! The screen is deliberately staged ahead of the EMI IPC commands. These
//! handlers never fake a successful write: they clearly report that the next
//! kernel/client integration gate is not connected yet.

use crate::MainWindow;
use slint::ComponentHandle;

pub(crate) fn attach_emi_preview(window: &MainWindow) {
    let weak = window.as_weak();

    window.on_emi_refresh_requested({
        let weak = weak.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_emi_status_text(
                    "EMI screen is ready. Typed account-list IPC is the next integration gate."
                        .into(),
                );
            }
        }
    });

    window.on_emi_account_selected({
        let weak = weak.clone();
        move |_account_id| {
            if let Some(ui) = weak.upgrade() {
                ui.set_emi_status_text(
                    "Account selection is local only; installment loading will be enabled with EMI IPC."
                        .into(),
                );
            }
        }
    });

    window.on_emi_create_account_requested({
        let weak = weak.clone();
        move |_kind, _currency, _exponent, _principal, _rate, _apr, _tenure, _method,
              _behavior, _benchmark, _compounds, _upfront, _monthly, _first_due, _rate_resets| {
            if let Some(ui) = weak.upgrade() {
                ui.set_emi_status_text(
                    "No loan was created. The authenticated create-account IPC command is not connected yet."
                        .into(),
                );
            }
        }
    });

    window.on_emi_installment_selected({
        let weak = weak.clone();
        move |_installment_id| {
            if let Some(ui) = weak.upgrade() {
                ui.set_emi_status_text(
                    "Installment selection is local only; payment-source validation is not connected yet."
                        .into(),
                );
            }
        }
    });

    window.on_emi_payment_source_selected({
        let weak = weak.clone();
        move |_transaction_id| {
            if let Some(ui) = weak.upgrade() {
                ui.set_emi_status_text(
                    "Payment source selected locally. No transaction has been confirmed or allocated."
                        .into(),
                );
            }
        }
    });

    window.on_emi_payment_requested({
        let weak = weak.clone();
        move |_account, _installment, _transaction, _amount, _principal, _interest, _fees| {
            if let Some(ui) = weak.upgrade() {
                ui.set_emi_status_text(
                    "No payment was posted. Payment-source confirmation and allocation IPC are the next gate."
                        .into(),
                );
            }
        }
    });

    window.on_emi_prepayment_requested({
        let weak = weak.clone();
        move |_account, _transaction, _amount, _effective_installment| {
            if let Some(ui) = weak.upgrade() {
                ui.set_emi_status_text(
                    "No prepayment was posted and no schedule was replaced. Recast IPC must preserve the request ID across retries."
                        .into(),
                );
            }
        }
    });

    window.on_emi_reversal_requested({
        let weak = weak.clone();
        move |_account, _allocation, _amount, _principal, _interest, _fees, _reason| {
            if let Some(ui) = weak.upgrade() {
                ui.set_emi_status_text(
                    "No reversal was created. Append-only reversal IPC and basis checks are not connected yet."
                        .into(),
                );
            }
        }
    });

    window.on_emi_budget_assignment_requested({
        let weak = weak.clone();
        move |_account, _installment, _budget, _currency| {
            if let Some(ui) = weak.upgrade() {
                ui.set_emi_status_text(
                    "No budget commitment was assigned. The transactional budget-link command is not connected yet."
                        .into(),
                );
            }
        }
    });
}
