use crate::core::types::*;
use crate::core::utils::errors::AppError;

// Tax Side Profiles

impl TaxProfile {
    pub fn simple_income_tax(rate: f64) -> Self {
        Self {
            rules: vec![TaxRule {
                domain: TaxDomain::Income,
                rate_percent: rate,
                base: TaxBase::PercentageOfIncome,
                priority: 10,
                enabled: true,
            }],
        }
    }

    pub fn investment_tax(capital_gains_rate: f64) -> Self {
        Self {
            rules: vec![TaxRule {
                domain: TaxDomain::CapitalGains,
                rate_percent: capital_gains_rate,
                base: TaxBase::PercentageOfAmount,
                priority: 10,
                enabled: true,
            }],
        }
    }

    pub fn insurance_tax(rate: f64) -> Self {
        Self {
            rules: vec![TaxRule {
                domain: TaxDomain::Insurance,
                rate_percent: rate,
                base: TaxBase::PercentageOfAmount,
                priority: 5,
                enabled: true,
            }],
        }
    }

    pub fn custom(rules: Vec<TaxRule>) -> Self {
        Self { rules }
    }

    pub fn variants() -> &'static [&'static str] {
        &[
            "simple_income_tax",
            "investment_tax",
            "insurance_tax",
            "custom",
        ]
    }

    pub fn from_name(name: &str, rate: Option<f64>) -> Result<Self, AppError> {
        match name {
            "simple_income_tax" => Ok(Self::simple_income_tax(rate.unwrap_or(10.0))),
            "investment_tax" => Ok(Self::investment_tax(rate.unwrap_or(15.0))),
            "insurance_tax" => Ok(Self::insurance_tax(rate.unwrap_or(5.0))),
            "custom" => Err(AppError::InvalidInput(
                "Custom tax profile requires explicit rules".into(),
            )),
            _ => Err(AppError::InvalidInput(format!(
                "Unknown tax profile '{}'",
                name
            ))),
        }
    }
}
