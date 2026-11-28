use crate::core::types::*;
use crate::core::utils::errors::AppError;

// Cashflow Side Profiles

impl CashflowProfile {
    /// Classic 50-30-20 rule (STRICT, no redistribution)
    pub fn fifty_thirty_twenty() -> Self {
        Self {
            mode: CashflowMode::FixedRatio,
            rules: vec![
                CashflowRule {
                    bucket: CashflowBucket::Essentials,
                    min_percent: 50.0,
                    max_percent: 50.0, // 🔒 fixed
                    priority: 0,
                },
                CashflowRule {
                    bucket: CashflowBucket::FinancialStability,
                    min_percent: 20.0,
                    max_percent: 20.0,
                    priority: 0,
                },
                CashflowRule {
                    bucket: CashflowBucket::Lifestyle,
                    min_percent: 30.0,
                    max_percent: 30.0,
                    priority: 0,
                },
            ],
        }
    }

    /// Flexible, priority-based
    pub fn student() -> Self {
        Self {
            mode: CashflowMode::PriorityBased,
            rules: vec![
                CashflowRule {
                    bucket: CashflowBucket::Essentials,
                    min_percent: 60.0,
                    max_percent: 70.0,
                    priority: 10,
                },
                CashflowRule {
                    bucket: CashflowBucket::FinancialStability,
                    min_percent: 10.0,
                    max_percent: 20.0,
                    priority: 8,
                },
                CashflowRule {
                    bucket: CashflowBucket::Lifestyle,
                    min_percent: 10.0,
                    max_percent: 20.0,
                    priority: 4,
                },
            ],
        }
    }

    pub fn family() -> Self {
        Self {
            mode: CashflowMode::PriorityBased,
            rules: vec![
                CashflowRule {
                    bucket: CashflowBucket::Essentials,
                    min_percent: 65.0,
                    max_percent: 75.0,
                    priority: 10,
                },
                CashflowRule {
                    bucket: CashflowBucket::FinancialStability,
                    min_percent: 15.0,
                    max_percent: 25.0,
                    priority: 9,
                },
                CashflowRule {
                    bucket: CashflowBucket::Lifestyle,
                    min_percent: 5.0,
                    max_percent: 15.0,
                    priority: 3,
                },
            ],
        }
    }

    pub fn young_professional() -> Self {
        Self {
            mode: CashflowMode::PriorityBased,
            rules: vec![
                CashflowRule {
                    bucket: CashflowBucket::Essentials,
                    min_percent: 45.0,
                    max_percent: 55.0,
                    priority: 10,
                },
                CashflowRule {
                    bucket: CashflowBucket::FinancialStability,
                    min_percent: 25.0,
                    max_percent: 35.0,
                    priority: 9,
                },
                CashflowRule {
                    bucket: CashflowBucket::Lifestyle,
                    min_percent: 15.0,
                    max_percent: 25.0,
                    priority: 6,
                },
            ],
        }
    }

    pub fn variants() -> &'static [&'static str] {
        &[
            "fifty_thirty_twenty",
            "student",
            "family",
            "young_professional",
        ]
    }

    pub fn from_name(name: &str) -> Result<Self, AppError> {
        match name {
            "fifty_thirty_twenty" => Ok(Self::fifty_thirty_twenty()),
            "student" => Ok(Self::student()),
            "family" => Ok(Self::family()),
            "young_professional" => Ok(Self::young_professional()),
            _ => Err(AppError::InvalidInput(format!(
                "Unknown cashflow profile '{}'",
                name
            ))),
        }
    }
}
