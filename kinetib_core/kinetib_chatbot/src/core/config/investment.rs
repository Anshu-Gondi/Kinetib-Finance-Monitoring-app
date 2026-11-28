use crate::core::types::*;
use crate::core::utils::errors::AppError;

// Investment Side Profiles

impl InvestmentProfile {
    pub fn young_professional_high_growth() -> Self {
        Self {
            life_stage: LifeStage::YoungProfessional,
            risk_tolerance: RiskTolerance::High,
            rules: vec![
                InvestmentRule {
                    goal: InvestmentGoal::EmergencyBuffer,
                    min_percent: 10.0,
                    max_percent: 15.0,
                    priority: 10,
                    allocation: vec![AssetAllocation {
                        asset: AssetClass::Cash,
                        percent: 100.0,
                    }],
                },
                InvestmentRule {
                    goal: InvestmentGoal::WealthGrowth,
                    min_percent: 40.0,
                    max_percent: 70.0,
                    priority: 9,
                    allocation: vec![
                        AssetAllocation {
                            asset: AssetClass::Equity,
                            percent: 80.0,
                        },
                        AssetAllocation {
                            asset: AssetClass::Debt,
                            percent: 20.0,
                        },
                    ],
                },
                InvestmentRule {
                    goal: InvestmentGoal::Retirement,
                    min_percent: 20.0,
                    max_percent: 40.0,
                    priority: 8,
                    allocation: vec![
                        AssetAllocation {
                            asset: AssetClass::Equity,
                            percent: 70.0,
                        },
                        AssetAllocation {
                            asset: AssetClass::Debt,
                            percent: 30.0,
                        },
                    ],
                },
            ],
        }
    }

    pub fn growing_family_balanced() -> Self {
        Self {
            life_stage: LifeStage::GrowingFamily,
            risk_tolerance: RiskTolerance::Moderate,
            rules: vec![
                InvestmentRule {
                    goal: InvestmentGoal::ChildEducation,
                    min_percent: 15.0,
                    max_percent: 25.0,
                    priority: 10,
                    allocation: vec![
                        AssetAllocation {
                            asset: AssetClass::Hybrid,
                            percent: 60.0,
                        },
                        AssetAllocation {
                            asset: AssetClass::Debt,
                            percent: 40.0,
                        },
                    ],
                },
                InvestmentRule {
                    goal: InvestmentGoal::HomePurchase,
                    min_percent: 10.0,
                    max_percent: 20.0,
                    priority: 9,
                    allocation: vec![
                        AssetAllocation {
                            asset: AssetClass::Debt,
                            percent: 70.0,
                        },
                        AssetAllocation {
                            asset: AssetClass::Cash,
                            percent: 30.0,
                        },
                    ],
                },
                InvestmentRule {
                    goal: InvestmentGoal::Retirement,
                    min_percent: 25.0,
                    max_percent: 40.0,
                    priority: 8,
                    allocation: vec![
                        AssetAllocation {
                            asset: AssetClass::Equity,
                            percent: 60.0,
                        },
                        AssetAllocation {
                            asset: AssetClass::Debt,
                            percent: 40.0,
                        },
                    ],
                },
            ],
        }
    }

    pub fn retiree_income_focused() -> Self {
        Self {
            life_stage: LifeStage::Retiree,
            risk_tolerance: RiskTolerance::Low,
            rules: vec![
                InvestmentRule {
                    goal: InvestmentGoal::IncomeGeneration,
                    min_percent: 50.0,
                    max_percent: 70.0,
                    priority: 10,
                    allocation: vec![
                        AssetAllocation {
                            asset: AssetClass::Debt,
                            percent: 70.0,
                        },
                        AssetAllocation {
                            asset: AssetClass::RealAssets,
                            percent: 30.0,
                        },
                    ],
                },
                InvestmentRule {
                    goal: InvestmentGoal::HealthcareContingency,
                    min_percent: 10.0,
                    max_percent: 20.0,
                    priority: 9,
                    allocation: vec![AssetAllocation {
                        asset: AssetClass::Cash,
                        percent: 100.0,
                    }],
                },
                InvestmentRule {
                    goal: InvestmentGoal::LegacyPlanning,
                    min_percent: 5.0,
                    max_percent: 15.0,
                    priority: 7,
                    allocation: vec![
                        AssetAllocation {
                            asset: AssetClass::Equity,
                            percent: 50.0,
                        },
                        AssetAllocation {
                            asset: AssetClass::Debt,
                            percent: 50.0,
                        },
                    ],
                },
            ],
        }
    }

    pub fn variants() -> &'static [&'static str] {
        &[
            "young_professional_high_growth",
            "growing_family_balanced",
            "retiree_income_focused",
        ]
    }

    pub fn from_name(name: &str) -> Result<Self, AppError> {
        match name {
            "young_professional_high_growth" => Ok(Self::young_professional_high_growth()),
            "growing_family_balanced" => Ok(Self::growing_family_balanced()),
            "retiree_income_focused" => Ok(Self::retiree_income_focused()),
            _ => Err(AppError::InvalidInput(format!(
                "Unknown investment profile '{}'",
                name
            ))),
        }
    }
}
