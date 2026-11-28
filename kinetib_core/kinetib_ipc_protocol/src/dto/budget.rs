//! Bounded budget IPC DTOs. Amounts are integer minor currency units.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CreateBudgetRequest {
    pub category: String,
    pub amount_minor_units: i64,
    pub period_start_unix: i64,
    pub period_end_unix: Option<i64>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct UpdateBudgetRequest {
    pub id: i64,
    pub expected_revision: i64,
    pub category: String,
    pub amount_minor_units: i64,
    pub period_start_unix: i64,
    pub period_end_unix: Option<i64>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DeleteBudgetRequest {
    pub id: i64,
    pub expected_revision: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BudgetRecord {
    pub id: i64,
    /// Stable cross-device identity; omitted for LocalOnly allocations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_id: Option<Uuid>,
    pub category: String,
    pub amount_minor_units: i64,
    /// Actual expenditure recorded by transaction rows.
    pub spent_minor_units: i64,
    /// Unpaid EMI amounts scheduled for this budget period.
    pub planned_commitment_minor_units: i64,
    /// Actual expenditure plus outstanding planned EMI commitments.
    pub committed_minor_units: i64,
    pub remaining_minor_units: i64,
    /// Actual expenditure percentage multiplied by 100.
    pub utilization_percent_x100: i64,
    /// Actual plus planned commitment percentage multiplied by 100.
    pub committed_utilization_percent_x100: i64,
    pub period_start_unix: i64,
    pub period_end_unix: Option<i64>,
    pub is_active: bool,
    pub revision: i64,
}

impl BudgetRecord {
    pub fn is_well_formed(&self) -> bool {
        let committed = self
            .spent_minor_units
            .checked_add(self.planned_commitment_minor_units);
        let expected_actual_ratio = if self.amount_minor_units > 0 && self.spent_minor_units >= 0 {
            (i128::from(self.spent_minor_units) * 10_000) / i128::from(self.amount_minor_units)
        } else {
            -1
        };
        let expected_committed_ratio = if self.amount_minor_units > 0
            && self.committed_minor_units >= 0
        {
            (i128::from(self.committed_minor_units) * 10_000) / i128::from(self.amount_minor_units)
        } else {
            -1
        };
        self.id > 0
            && self.revision > 0
            && self.sync_id.is_none_or(|sync_id| !sync_id.is_nil())
            && self.amount_minor_units > 0
            && self.spent_minor_units >= 0
            && self.planned_commitment_minor_units >= 0
            && committed == Some(self.committed_minor_units)
            && self.committed_minor_units >= 0
            && self.remaining_minor_units
                == self
                    .amount_minor_units
                    .saturating_sub(self.committed_minor_units)
                    .max(0)
            && i128::from(self.utilization_percent_x100) == expected_actual_ratio
            && i128::from(self.committed_utilization_percent_x100) == expected_committed_ratio
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BudgetPage {
    pub items: Vec<BudgetRecord>,
}

impl BudgetPage {
    pub fn is_well_formed(&self) -> bool {
        self.items.iter().all(BudgetRecord::is_well_formed)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DeleteBudgetResult {
    pub budget_id: i64,
    pub deleted: bool,
}

#[cfg(test)]
mod tests {
    use super::BudgetRecord;
    use uuid::Uuid;

    fn sample(sync_id: Option<Uuid>) -> BudgetRecord {
        BudgetRecord {
            id: 1,
            sync_id,
            category: "Food".into(),
            amount_minor_units: 10_000,
            spent_minor_units: 2_500,
            planned_commitment_minor_units: 0,
            committed_minor_units: 2_500,
            remaining_minor_units: 7_500,
            utilization_percent_x100: 2_500,
            committed_utilization_percent_x100: 2_500,
            period_start_unix: 1_800_000_000,
            period_end_unix: None,
            is_active: true,
            revision: 2,
        }
    }

    #[test]
    fn budget_record_exposes_actual_and_planned_commitments_separately() {
        let mut record = sample(None);
        record.planned_commitment_minor_units = 1_250;
        record.committed_minor_units = 3_750;
        record.remaining_minor_units = 6_250;
        record.committed_utilization_percent_x100 = 3_750;
        assert!(record.is_well_formed());
        record.remaining_minor_units = 7_500;
        assert!(!record.is_well_formed());
    }

    #[test]
    fn local_budget_omits_cloud_identity_and_keeps_local_revision() {
        let record = sample(None);
        assert!(record.is_well_formed());
        let value = serde_json::to_value(&record).unwrap();
        assert!(value.get("sync_id").is_none());
        assert_eq!(value["revision"], 2);
    }

    #[test]
    fn cloud_budget_requires_a_non_nil_sync_identity() {
        assert!(sample(Some(Uuid::from_u128(1))).is_well_formed());
        assert!(!sample(Some(Uuid::nil())).is_well_formed());
        let mut invalid_revision = sample(Some(Uuid::from_u128(1)));
        invalid_revision.revision = 0;
        assert!(!invalid_revision.is_well_formed());
    }
}
