//! Low-copy Slint models for EMI display rows.
//!
//! Call these on the Slint UI thread. Each function consumes its input Vec and
//! transfers ownership of every row into one VecModel. The returned ModelRc
//! shares that model by Rc; it does not clone the row Vec or its strings.

use crate::{EmiAccountRow, EmiInstallmentRow, EmiPaymentSourceRow};
use slint::{ModelRc, VecModel};
use std::rc::Rc;

/// Move account rows into a reference-counted Slint model without cloning them.
pub fn account_model(rows: Vec<EmiAccountRow>) -> ModelRc<EmiAccountRow> {
    Rc::new(VecModel::from(rows)).into()
}

/// Move installment rows into a reference-counted Slint model without cloning them.
pub fn installment_model(rows: Vec<EmiInstallmentRow>) -> ModelRc<EmiInstallmentRow> {
    Rc::new(VecModel::from(rows)).into()
}

/// Move payment-source rows into a reference-counted Slint model without cloning them.
pub fn payment_source_model(rows: Vec<EmiPaymentSourceRow>) -> ModelRc<EmiPaymentSourceRow> {
    Rc::new(VecModel::from(rows)).into()
}
