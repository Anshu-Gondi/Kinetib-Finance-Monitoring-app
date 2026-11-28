use crate::core::types::*;
use crate::core::utils::errors::AppError;

// Budget Side Profiles

impl BudgetProfile {
    pub fn single_young_professional() -> Self {
        Self {
            rules: vec![
                BudgetRule {
                    category: BudgetCategory::Housing,
                    min_percent: 25.0,
                    max_percent: 35.0,
                    priority: 10,
                },
                BudgetRule {
                    category: BudgetCategory::Food,
                    min_percent: 10.0,
                    max_percent: 15.0,
                    priority: 8,
                },
                BudgetRule {
                    category: BudgetCategory::Transportation,
                    min_percent: 5.0,
                    max_percent: 10.0,
                    priority: 7,
                },
                BudgetRule {
                    category: BudgetCategory::Savings,
                    min_percent: 15.0,
                    max_percent: 30.0,
                    priority: 9,
                },
                BudgetRule {
                    category: BudgetCategory::Lifestyle,
                    min_percent: 5.0,
                    max_percent: 15.0,
                    priority: 4,
                },
            ],
        }
    }

    pub fn single_parent() -> Self {
        Self {
            rules: vec![
                BudgetRule {
                    category: BudgetCategory::Housing,
                    min_percent: 30.0,
                    max_percent: 40.0,
                    priority: 10,
                },
                BudgetRule {
                    category: BudgetCategory::Childcare,
                    min_percent: 10.0,
                    max_percent: 20.0,
                    priority: 9,
                },
                BudgetRule {
                    category: BudgetCategory::Education,
                    min_percent: 5.0,
                    max_percent: 10.0,
                    priority: 8,
                },
                BudgetRule {
                    category: BudgetCategory::Healthcare,
                    min_percent: 5.0,
                    max_percent: 10.0,
                    priority: 9,
                },
                BudgetRule {
                    category: BudgetCategory::EmergencyFund,
                    min_percent: 10.0,
                    max_percent: 20.0,
                    priority: 10,
                },
            ],
        }
    }

    pub fn couple_with_dependents() -> Self {
        Self {
            rules: vec![
                BudgetRule {
                    category: BudgetCategory::Housing,
                    min_percent: 30.0,
                    max_percent: 40.0,
                    priority: 10,
                },
                BudgetRule {
                    category: BudgetCategory::Food,
                    min_percent: 15.0,
                    max_percent: 20.0,
                    priority: 9,
                },
                BudgetRule {
                    category: BudgetCategory::Healthcare,
                    min_percent: 8.0,
                    max_percent: 12.0,
                    priority: 9,
                },
                BudgetRule {
                    category: BudgetCategory::Savings,
                    min_percent: 10.0,
                    max_percent: 25.0,
                    priority: 8,
                },
                BudgetRule {
                    category: BudgetCategory::Education,
                    min_percent: 5.0,
                    max_percent: 15.0,
                    priority: 7,
                },
            ],
        }
    }

    pub fn apply_rural_adjustments(&mut self) {
        for rule in &mut self.rules {
            if rule.category == BudgetCategory::Transportation {
                rule.max_percent += 5.0;
            }
        }
    }

    pub fn variants() -> &'static [&'static str] {
        &[
            "single_young_professional",
            "single_parent",
            "couple_with_dependents",
        ]
    }

    pub fn from_name(name: &str) -> Result<Self, AppError> {
        match name {
            "single_young_professional" => Ok(Self::single_young_professional()),
            "single_parent" => Ok(Self::single_parent()),
            "couple_with_dependents" => Ok(Self::couple_with_dependents()),
            _ => Err(AppError::InvalidInput(format!(
                "Unknown budget profile '{}'",
                name
            ))),
        }
    }
}
