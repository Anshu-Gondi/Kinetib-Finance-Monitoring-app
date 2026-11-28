use crate::core::types::*;

// Alert Policy Default

impl AlertPolicy {
    /// Default – conservative, general-purpose
    pub fn standard() -> Self {
        Self {
            target_warning_percent: 10.0,
            target_critical_percent: 20.0,
            trend_warning_percent: 15.0,
        }
    }

    /// More aggressive monitoring (e.g., single parent, health-focused)
    pub fn strict() -> Self {
        Self {
            target_warning_percent: 5.0,
            target_critical_percent: 15.0,
            trend_warning_percent: 10.0,
        }
    }

    /// Relaxed monitoring (e.g., retiree)
    pub fn relaxed() -> Self {
        Self {
            target_warning_percent: 15.0,
            target_critical_percent: 30.0,
            trend_warning_percent: 20.0,
        }
    }

    /// Full customization (mirror EMI/Loan)
    pub fn custom(
        target_warning_percent: f64,
        target_critical_percent: f64,
        trend_warning_percent: f64,
    ) -> Self {
        Self {
            target_warning_percent,
            target_critical_percent,
            trend_warning_percent,
        }
    }
}
