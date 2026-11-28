// src/core/finance/loans.rs

use crate::core::finance::emi::is_emi_affordable;
use crate::core::types::*;
use crate::core::utils::domain_error::DomainError;
use crate::core::utils::errors::AppError;

pub fn assess_loan_checked(
    request: &LoanRequest,
    policy: &LoanPolicy,
) -> Result<LoanAssessment, AppError> {
    if !request.monthly_income.is_finite() || request.monthly_income <= 0.0 {
        return Err(AppError::InvalidInput(
            "Monthly income must be positive and finite".to_string(),
        ));
    }
    if !request.existing_emi.is_finite() || request.existing_emi < 0.0 {
        return Err(AppError::InvalidInput(
            "Existing monthly EMI commitments must be finite and non-negative".to_string(),
        ));
    }
    if !request.requested_emi.is_finite() || request.requested_emi <= 0.0 {
        return Err(AppError::InvalidInput(
            "Requested monthly EMI must be positive and finite".to_string(),
        ));
    }

    // Joint income is accepted only as a separate, explicit input. Never assume
    // that another borrower contributes the primary borrower's income.
    let household_income = if request.is_joint {
        if !policy.emi_policy.joint_borrowers {
            return Err(AppError::InvalidInput(
                "Joint borrower assessment is disabled by the selected policy".to_string(),
            ));
        }
        let joint_income = request.joint_monthly_income.ok_or_else(|| {
            AppError::InvalidInput(
                "Joint borrower monthly income must be entered explicitly".to_string(),
            )
        })?;
        if !joint_income.is_finite() || joint_income <= 0.0 {
            return Err(AppError::InvalidInput(
                "Joint borrower monthly income must be positive and finite".to_string(),
            ));
        }
        request.monthly_income + joint_income
    } else {
        if request.joint_monthly_income.is_some() {
            return Err(AppError::InvalidInput(
                "Joint borrower income was supplied for a non-joint assessment".to_string(),
            ));
        }
        request.monthly_income
    };
    if !household_income.is_finite() || household_income <= 0.0 {
        return Err(AppError::InvalidInput(
            "Combined household income is outside the supported range".to_string(),
        ));
    }

    match request.purpose {
        LoanPurpose::Business if !policy.allow_business_loans => {
            return Err(AppError::Domain(DomainError::ProfileInvariantViolated {
                reason: "Business loans not allowed by the selected policy".to_string(),
            }));
        }
        LoanPurpose::Personal if !policy.allow_personal_loans => {
            return Err(AppError::Domain(DomainError::ProfileInvariantViolated {
                reason: "Personal loans not allowed by the selected policy".to_string(),
            }));
        }
        _ => {}
    }

    // Check the complete monthly debt obligation, not only the proposed EMI.
    let total_emi = request.existing_emi + request.requested_emi;
    if !total_emi.is_finite() {
        return Err(AppError::InvalidInput(
            "Combined EMI commitments exceed the supported range".to_string(),
        ));
    }
    is_emi_affordable(total_emi, household_income, &policy.emi_policy).map_err(AppError::from)?;

    let max_by_debt_ratio = household_income * policy.emi_policy.max_emi_percent / 100.0;
    let max_by_surplus = household_income * (100.0 - policy.emi_policy.min_surplus_percent) / 100.0;
    let max_allowed_emi = (max_by_debt_ratio.min(max_by_surplus) - request.existing_emi).max(0.0);
    Ok(LoanAssessment {
        approved: true,
        max_allowed_emi,
        reason: "Affordability policy passed using explicitly entered household figures; this is not lender approval or credit underwriting".to_string(),
    })
}

pub fn assess_loan(request: &LoanRequest, policy: &LoanPolicy) -> LoanAssessment {
    match assess_loan_checked(request, policy) {
        Ok(assessment) => assessment,
        Err(err) => LoanAssessment {
            approved: false,
            max_allowed_emi: 0.0,
            reason: err.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn salaried_personal_loan_approved() {
        let policy = LoanPolicy::salaried();

        let request = LoanRequest {
            monthly_income: 80_000.0,
            joint_monthly_income: None,
            existing_emi: 10_000.0,
            requested_emi: 20_000.0,
            purpose: LoanPurpose::Personal,
            is_joint: false,
        };

        let result = assess_loan(&request, &policy);
        assert!(result.approved);
    }

    #[test]
    fn business_loan_rejected_for_salaried() {
        let policy = LoanPolicy::salaried();

        let request = LoanRequest {
            monthly_income: 80_000.0,
            joint_monthly_income: None,
            existing_emi: 5_000.0,
            requested_emi: 15_000.0,
            purpose: LoanPurpose::Business,
            is_joint: false,
        };

        let result = assess_loan(&request, &policy);
        assert!(!result.approved);
    }

    #[test]
    fn low_income_rejected_due_to_affordability() {
        let policy = LoanPolicy::low_income();

        let request = LoanRequest {
            monthly_income: 30_000.0,
            joint_monthly_income: None,
            existing_emi: 5_000.0,
            requested_emi: 15_000.0,
            purpose: LoanPurpose::Personal,
            is_joint: false,
        };

        let result = assess_loan(&request, &policy);
        assert!(!result.approved);
    }

    #[test]
    fn custom_emi_policy_allows_edge() {
        let custom_emi = EmiPolicy::custom(60.0, 10.0, IncomeType::Variable, false);
        let custom_policy = LoanPolicy::custom(custom_emi, true, true);

        let request1 = LoanRequest {
            monthly_income: 50_000.0,
            joint_monthly_income: None,
            existing_emi: 0.0,
            requested_emi: 28_000.0, // 56% → allowed
            purpose: LoanPurpose::Personal,
            is_joint: false,
        };
        assert!(assess_loan(&request1, &custom_policy).approved);

        let request2 = LoanRequest {
            monthly_income: 50_000.0,
            joint_monthly_income: None,
            existing_emi: 0.0,
            requested_emi: 31_000.0, // 62% → exceeds 60%
            purpose: LoanPurpose::Personal,
            is_joint: false,
        };
        assert!(!assess_loan(&request2, &custom_policy).approved);
    }

    #[test]
    fn custom_loan_policy_disallows_business() {
        let emi_policy = EmiPolicy::custom(40.0, 20.0, IncomeType::Salaried, false);
        let loan_policy = LoanPolicy::custom(emi_policy, false, true);

        let request = LoanRequest {
            monthly_income: 80_000.0,
            joint_monthly_income: None,
            existing_emi: 0.0,
            requested_emi: 20_000.0,
            purpose: LoanPurpose::Business,
            is_joint: false,
        };
        assert!(!assess_loan(&request, &loan_policy).approved);
    }

    #[test]
    fn custom_loan_policy_allows_personal_with_joint() {
        let emi_policy = EmiPolicy::custom(45.0, 25.0, IncomeType::Salaried, true);
        let loan_policy = LoanPolicy::custom(emi_policy, true, true);

        let request = LoanRequest {
            monthly_income: 100_000.0,
            joint_monthly_income: Some(50_000.0),
            existing_emi: 10_000.0,
            requested_emi: 40_000.0,
            purpose: LoanPurpose::Personal,
            is_joint: true,
        };

        let result = assess_loan(&request, &loan_policy);
        assert!(result.approved);
    }

    // 🔹 New tests for joint borrower and existing EMI logic

    #[test]
    fn joint_borrower_with_explicit_income_is_assessed() {
        let emi_policy = EmiPolicy::custom(50.0, 10.0, IncomeType::Salaried, true);
        let loan_policy = LoanPolicy::custom(emi_policy, true, true);

        let request = LoanRequest {
            monthly_income: 50_000.0,
            joint_monthly_income: Some(50_000.0),
            existing_emi: 10_000.0,
            requested_emi: 35_000.0,
            purpose: LoanPurpose::Personal,
            is_joint: true,
        };

        let result = assess_loan(&request, &loan_policy);
        assert!(result.approved);
    }

    #[test]
    fn existing_emi_reduces_available_income() {
        let emi_policy = EmiPolicy::custom(50.0, 10.0, IncomeType::Salaried, false);
        let loan_policy = LoanPolicy::custom(emi_policy, true, true);

        let request = LoanRequest {
            monthly_income: 60_000.0,
            joint_monthly_income: None,
            existing_emi: 20_000.0, // Existing EMI is included in total debt service.
            requested_emi: 25_000.0,
            purpose: LoanPurpose::Personal,
            is_joint: false,
        };

        let result = assess_loan(&request, &loan_policy);
        assert!(!result.approved); // ❌ fails affordability
    }
    #[test]
    fn affordability_does_not_require_credit_score_data() {
        let policy = LoanPolicy::custom(
            EmiPolicy::custom(50.0, 10.0, IncomeType::Salaried, false),
            true,
            true,
        );
        let request = LoanRequest {
            monthly_income: 80_000.0,
            joint_monthly_income: None,
            existing_emi: 10_000.0,
            requested_emi: 20_000.0,
            purpose: LoanPurpose::Personal,
            is_joint: false,
        };
        let result = assess_loan(&request, &policy);
        assert!(result.approved);
    }

    #[test]
    fn joint_assessment_respects_policy_permission() {
        let policy = LoanPolicy::custom(
            EmiPolicy::custom(50.0, 10.0, IncomeType::Salaried, false),
            true,
            true,
        );
        let request = LoanRequest {
            monthly_income: 50_000.0,
            joint_monthly_income: Some(40_000.0),
            existing_emi: 0.0,
            requested_emi: 20_000.0,
            purpose: LoanPurpose::Personal,
            is_joint: true,
        };
        assert!(!assess_loan(&request, &policy).approved);
    }

    #[test]
    fn joint_assessment_rejects_unprovided_joint_income() {
        let policy = LoanPolicy::custom(
            EmiPolicy::custom(50.0, 10.0, IncomeType::Salaried, true),
            true,
            true,
        );
        let request = LoanRequest {
            monthly_income: 50_000.0,
            joint_monthly_income: None,
            existing_emi: 0.0,
            requested_emi: 20_000.0,
            purpose: LoanPurpose::Personal,
            is_joint: true,
        };
        assert!(!assess_loan(&request, &policy).approved);
    }
}
