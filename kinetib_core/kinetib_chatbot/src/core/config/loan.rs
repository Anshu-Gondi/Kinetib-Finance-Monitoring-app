use crate::core::types::*;
use crate::core::utils::errors::AppError;

// Loan Policy Default

impl LoanPolicy {
    pub fn salaried() -> Self {
        Self {
            emi_policy: EmiPolicy::salaried(),
            allow_business_loans: false,
            allow_personal_loans: true,
        }
    }

    pub fn self_employed() -> Self {
        Self {
            emi_policy: EmiPolicy::self_employed(),
            allow_business_loans: true,
            allow_personal_loans: true,
        }
    }

    pub fn high_income() -> Self {
        Self {
            emi_policy: EmiPolicy::high_income(),
            allow_business_loans: true,
            allow_personal_loans: true,
        }
    }

    pub fn low_income() -> Self {
        Self {
            emi_policy: EmiPolicy::low_income(),
            allow_business_loans: false,
            allow_personal_loans: false,
        }
    }

    pub fn joint_borrowers() -> Self {
        Self {
            emi_policy: EmiPolicy::joint_borrowers(),
            allow_business_loans: true,
            allow_personal_loans: true,
        }
    }

    pub fn custom(
        emi_policy: EmiPolicy,
        allow_business_loans: bool,
        allow_personal_loans: bool,
    ) -> Self {
        Self {
            emi_policy,
            allow_business_loans,
            allow_personal_loans,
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
                "Unknown loan policy '{}'",
                name
            ))),
        }
    }
}

/*
   Configuration of Math side parts like stats and  similarity calculations are in src/core/math/
*/
