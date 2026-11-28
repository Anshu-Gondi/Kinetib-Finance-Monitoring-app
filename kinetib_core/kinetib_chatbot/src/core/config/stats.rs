use crate::core::types::*;
use crate::core::utils::errors::AppError;

// Stats Side Profiles
impl StatProfile {
    /// Young professional, high-growth focused
    pub fn young_professional_with_finance(tax: &TaxProfile, loan_policy: &LoanPolicy) -> Self {
        let max_emi_target = loan_policy.emi_policy.max_emi_percent;

        Self {
            metrics: vec![
                // ─── Health ─────────────────────
                StatMetric {
                    name: "BMI".into(),
                    category: StatCategory::Health,
                    value: 0.0,
                    target: Some(22.0),
                    measurement: MeasurementType::Float,
                    weight: 0.15,
                    history: vec![],
                },
                // ─── Finance (POLICY DRIVEN) ─────
                StatMetric {
                    name: "Net Worth".into(),
                    category: StatCategory::Finance,
                    value: 0.0,
                    target: Some(50_000.0),
                    measurement: MeasurementType::Float,
                    weight: 0.25,
                    history: vec![],
                },
                StatMetric {
                    name: "Emergency Fund (Months)".into(),
                    category: StatCategory::Finance,
                    value: 0.0,
                    target: Some(6.0),
                    measurement: MeasurementType::Float,
                    weight: 0.15,
                    history: vec![],
                },
                StatMetric {
                    name: "EMI Load %".into(),
                    category: StatCategory::Finance,
                    value: 0.0,
                    target: Some(max_emi_target),
                    measurement: MeasurementType::Percentage,
                    weight: 0.2,
                    history: vec![],
                },
                StatMetric {
                    name: "Effective Tax Rate".into(),
                    category: StatCategory::Finance,
                    value: 0.0,
                    target: Some(tax.rules.iter().map(|r| r.rate_percent).sum::<f64>()),
                    measurement: MeasurementType::Percentage,
                    weight: 0.1,
                    history: vec![],
                },
                // ─── Productivity ───────────────
                StatMetric {
                    name: "Focus Hours".into(),
                    category: StatCategory::Productivity,
                    value: 0.0,
                    target: Some(6.0),
                    measurement: MeasurementType::Float,
                    weight: 0.15,
                    history: vec![],
                },
            ],
            alert_policy: AlertPolicy::standard(),
        }
    }

    /// Family with dependents, balanced focus
    pub fn family_with_dependents_with_finance(loan_policy: &LoanPolicy) -> Self {
        Self {
            metrics: vec![
                StatMetric {
                    name: "Debt-to-Income Ratio".into(),
                    category: StatCategory::Finance,
                    value: 0.0,
                    target: Some(100.0 - loan_policy.emi_policy.min_surplus_percent),
                    measurement: MeasurementType::Percentage,
                    weight: 0.3,
                    history: vec![],
                },
                StatMetric {
                    name: "Retirement Savings".into(),
                    category: StatCategory::Finance,
                    value: 0.0,
                    target: Some(150_000.0),
                    measurement: MeasurementType::Float,
                    weight: 0.25,
                    history: vec![],
                },
                StatMetric {
                    name: "Emergency Fund".into(),
                    category: StatCategory::Finance,
                    value: 0.0,
                    target: Some(9.0), // months
                    measurement: MeasurementType::Float,
                    weight: 0.2,
                    history: vec![],
                },
            ],
            alert_policy: AlertPolicy::standard(),
        }
    }

    /// Retiree, income-focused
    pub fn retiree_income_focused_with_tax(tax: &TaxProfile) -> Self {
        Self {
            metrics: vec![
                StatMetric {
                    name: "Post-Tax Monthly Income".into(),
                    category: StatCategory::Finance,
                    value: 0.0,
                    target: Some(50_000.0),
                    measurement: MeasurementType::Float,
                    weight: 0.4,
                    history: vec![],
                },
                StatMetric {
                    name: "Healthcare Contingency".into(),
                    category: StatCategory::Finance,
                    value: 0.0,
                    target: Some(20_000.0),
                    measurement: MeasurementType::Float,
                    weight: 0.25,
                    history: vec![],
                },
                StatMetric {
                    name: "Tax Leakage %".into(),
                    category: StatCategory::Finance,
                    value: 0.0,
                    target: Some(tax.rules.iter().map(|r| r.rate_percent).sum()),
                    measurement: MeasurementType::Percentage,
                    weight: 0.15,
                    history: vec![],
                },
            ],
            alert_policy: AlertPolicy::relaxed(),
        }
    }

    /// Single parent, moderate-risk, highly tracked
    pub fn single_parent_profile() -> Self {
        Self {
            metrics: vec![
                // Health
                StatMetric {
                    name: "BMI".into(),
                    category: StatCategory::Health,
                    value: 0.0,
                    target: Some(23.0),
                    measurement: MeasurementType::Float,
                    weight: 0.15,
                    history: vec![],
                },
                StatMetric {
                    name: "Resting Heart Rate".into(),
                    category: StatCategory::Health,
                    value: 0.0,
                    target: Some(72.0),
                    measurement: MeasurementType::Integer,
                    weight: 0.1,
                    history: vec![],
                },
                // Finance
                StatMetric {
                    name: "Debt-to-Income Ratio".into(),
                    category: StatCategory::Finance,
                    value: 0.0,
                    target: Some(30.0),
                    measurement: MeasurementType::Percentage,
                    weight: 0.25,
                    history: vec![],
                },
                StatMetric {
                    name: "Emergency Fund".into(),
                    category: StatCategory::Finance,
                    value: 0.0,
                    target: Some(20_000.0),
                    measurement: MeasurementType::Float,
                    weight: 0.2,
                    history: vec![],
                },
                StatMetric {
                    name: "Childcare Hours".into(),
                    category: StatCategory::Lifestyle,
                    value: 0.0,
                    target: Some(50.0), // weekly hours covered
                    measurement: MeasurementType::Float,
                    weight: 0.1,
                    history: vec![],
                },
                // Productivity
                StatMetric {
                    name: "Focus Hours".into(),
                    category: StatCategory::Productivity,
                    value: 0.0,
                    target: Some(4.0),
                    measurement: MeasurementType::Float,
                    weight: 0.1,
                    history: vec![],
                },
            ],
            alert_policy: AlertPolicy::strict(),
        }
    }
    pub fn generate_alerts(&self) -> Result<Vec<StatAlert>, AppError> {
        crate::core::math::stats::generate_alerts(self)
    }

    pub fn variant(
        variant: StatProfileVariant,
        tax: Option<&TaxProfile>,
        loan_policy: Option<&LoanPolicy>,
    ) -> Result<Self, AppError> {
        match variant {
            StatProfileVariant::YoungProfessional => {
                let tax = tax.ok_or(AppError::InvalidInput(
                    "TaxProfile required for YoungProfessional".into(),
                ))?;
                let loan = loan_policy.ok_or(AppError::InvalidInput(
                    "LoanPolicy required for YoungProfessional".into(),
                ))?;

                Ok(Self::young_professional_with_finance(tax, loan))
            }

            StatProfileVariant::FamilyWithDependents => {
                let loan = loan_policy.ok_or(AppError::InvalidInput(
                    "LoanPolicy required for FamilyWithDependents".into(),
                ))?;

                Ok(Self::family_with_dependents_with_finance(loan))
            }

            StatProfileVariant::RetireeIncomeFocused => {
                let tax = tax.ok_or(AppError::InvalidInput(
                    "TaxProfile required for RetireeIncomeFocused".into(),
                ))?;

                Ok(Self::retiree_income_focused_with_tax(tax))
            }

            StatProfileVariant::SingleParent => Ok(Self::single_parent_profile()),
        }
    }

    /// String-based resolver (LLM / API / JSON / DB safe)
    pub fn from_name(
        name: &str,
        tax: Option<&TaxProfile>,
        loan_policy: Option<&LoanPolicy>,
    ) -> Result<Self, AppError> {
        let variant = match name.to_lowercase().as_str() {
            "young_professional" | "young-professional" | "young" => {
                StatProfileVariant::YoungProfessional
            }
            "family" | "family_with_dependents" | "dependents" => {
                StatProfileVariant::FamilyWithDependents
            }
            "retiree" | "retiree_income_focused" => StatProfileVariant::RetireeIncomeFocused,
            "single_parent" | "single-parent" => StatProfileVariant::SingleParent,
            _ => {
                return Err(AppError::InvalidInput(format!(
                    "Unknown StatProfile variant: {}",
                    name
                )));
            }
        };

        Self::variant(variant, tax, loan_policy)
    }
}
