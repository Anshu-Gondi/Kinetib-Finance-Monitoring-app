use crate::core::types::*;
use crate::core::utils::errors::AppError;

// Emergency Fund Policy Default

impl Default for EmergencyFundPolicy {
    fn default() -> Self {
        Self {
            months: 6.0,
            expense_multiplier: 1.0,
        }
    }
}

// Savings Policy Default

impl Default for SavingsPolicy {
    fn default() -> Self {
        Self {
            monthly_contribution: 0.0,
            annual_growth_rate: 0.0,
        }
    }
}

// Finance Profile Default

impl Default for FinanceProfile {
    fn default() -> Self {
        Self {
            emergency_fund: EmergencyFundPolicy::default(),
            savings: SavingsPolicy::default(),
        }
    }
}

// Finance Side Profiles

impl FinanceProfile {
    pub fn millionaire() -> Self {
        Self {
            emergency_fund: EmergencyFundPolicy {
                months: 1.0,
                expense_multiplier: 1.0,
            },
            savings: SavingsPolicy {
                monthly_contribution: 0.0,
                annual_growth_rate: 0.0,
            },
        }
    }

    pub fn conservative() -> Self {
        Self {
            emergency_fund: EmergencyFundPolicy {
                months: 12.0,
                expense_multiplier: 1.2,
            },
            savings: SavingsPolicy {
                monthly_contribution: 0.0,
                annual_growth_rate: 0.04,
            },
        }
    }

    pub fn variants() -> &'static [&'static str] {
        &["millionaire", "conservative", "default"]
    }

    pub fn from_name(name: &str) -> Result<Self, AppError> {
        match name {
            "millionaire" => Ok(Self::millionaire()),
            "conservative" => Ok(Self::conservative()),
            "default" => Ok(Self::default()),
            _ => Err(AppError::InvalidInput(format!(
                "Unknown finance profile '{}'",
                name
            ))),
        }
    }
}
