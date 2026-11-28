use crate::core::types::*;
use crate::core::utils::errors::AppError;

// EMI Policy Default

impl EmiPolicy {
    pub fn salaried() -> Self {
        Self {
            max_emi_percent: 40.0,
            min_surplus_percent: 30.0,
            income_type: IncomeType::Salaried,
            joint_borrowers: false,
        }
    }

    pub fn self_employed() -> Self {
        Self {
            max_emi_percent: 30.0,
            min_surplus_percent: 40.0,
            income_type: IncomeType::SelfEmployed,
            joint_borrowers: false,
        }
    }

    pub fn high_income() -> Self {
        Self {
            max_emi_percent: 50.0,
            min_surplus_percent: 25.0,
            income_type: IncomeType::Salaried,
            joint_borrowers: false,
        }
    }

    pub fn low_income() -> Self {
        Self {
            max_emi_percent: 25.0,
            min_surplus_percent: 50.0,
            income_type: IncomeType::Variable,
            joint_borrowers: false,
        }
    }

    pub fn joint_borrowers() -> Self {
        Self {
            max_emi_percent: 45.0,
            min_surplus_percent: 30.0,
            income_type: IncomeType::Salaried,
            joint_borrowers: true,
        }
    }

    pub fn custom(
        max_emi_percent: f64,
        min_surplus_percent: f64,
        income_type: IncomeType,
        joint_borrowers: bool,
    ) -> Self {
        Self {
            max_emi_percent,
            min_surplus_percent,
            income_type,
            joint_borrowers,
        }
    }

    pub fn variants() -> &'static [&'static str] {
        &[
            "salaried",
            "self_employed",
            "high_income",
            "low_income",
            "joint_borrowers",
        ]
    }

    pub fn from_name(name: &str) -> Result<Self, AppError> {
        match name {
            "salaried" => Ok(Self::salaried()),
            "self_employed" => Ok(Self::self_employed()),
            "high_income" => Ok(Self::high_income()),
            "low_income" => Ok(Self::low_income()),
            "joint_borrowers" => Ok(Self::joint_borrowers()),
            _ => Err(AppError::InvalidInput(format!(
                "Unknown EMI policy '{}'",
                name
            ))),
        }
    }
}
