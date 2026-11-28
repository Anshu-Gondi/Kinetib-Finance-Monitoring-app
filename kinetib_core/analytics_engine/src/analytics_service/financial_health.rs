use super::*;

// ---------------- FINANCIAL HEALTH SCORE ----------------
pub async fn financial_health_score(
    pool: &PgPool,
    user_id: i64,
) -> Result<FinancialHealthScoreResult, sqlx::Error> {
    let savings = savings_optimization_analysis(pool, user_id).await?;
    let stability = income_stability_analysis(pool, user_id).await?;

    // Missing burn-rate inputs must not become a zero burn rate and inflate
    // the user's financial-health score.
    let burn_rate = burn_rate_analysis(pool, user_id).await?.daily_burn_rate;

    let volatility_score = (100.0 - stability.income_volatility * 100.0).max(0.0);
    let burn_score = 100.0 / (1.0 + burn_rate);

    let score = safe_float(
        savings.saving_rate_percent * 0.4
            + stability.salary_predictability_score * 0.3
            + volatility_score * 0.2
            + burn_score * 0.1,
        0.0,
    );

    let risk_level = (if score > 75.0 {
        "low"
    } else if score > 50.0 {
        "medium"
    } else {
        "high"
    })
    .to_string();

    Ok(FinancialHealthScoreResult {
        score,
        savings_rate: savings.saving_rate_percent,
        income_stability: stability.salary_predictability_score,
        burn_rate,
        risk_level,
    })
}

// ---------------- SPENDING PATTERNS ----------------
pub async fn spending_patterns(
    pool: &PgPool,
    user_id: i64,
) -> Result<SpendingPatternResult, sqlx::Error> {
    let cat_res = category_summary(pool, user_id, None, None, Some("expense"), None, None).await?;
    let total: f64 = cat_res.data.iter().map(|p| p.total.abs()).sum();

    let patterns = cat_res
        .data
        .into_iter()
        .map(|p| {
            let percent = if total > 0.0 {
                (p.total.abs() / total) * 100.0
            } else {
                0.0
            };
            SpendingPatternPoint {
                category: p.category,
                percent: safe_float(percent, 0.0),
            }
        })
        .collect();

    Ok(SpendingPatternResult { patterns })
}

// ---------------- GOAL PROJECTION ----------------
/// Projects a savings goal from explicitly supplied, user-authorized values.
///
/// `current_savings` is a declared balance, not the sum of historic income
/// transactions. `average_monthly_savings` must be calculated by a trusted
/// consent-aware service before calling this pure projection boundary.
pub fn goal_projection_from_explicit_values(
    target_amount: f64,
    current_savings: f64,
    average_monthly_savings: f64,
) -> Result<GoalProjectionResult, sqlx::Error> {
    if !target_amount.is_finite()
        || !current_savings.is_finite()
        || !average_monthly_savings.is_finite()
        || target_amount < 0.0
        || current_savings < 0.0
        || average_monthly_savings < 0.0
    {
        return Err(sqlx::Error::Protocol(
            "goal projection requires finite, non-negative explicit balances and savings".into(),
        ));
    }

    let months_to_goal = if current_savings >= target_amount {
        0.0
    } else if average_monthly_savings <= 0.0 {
        -1.0
    } else {
        safe_float(
            (target_amount - current_savings) / average_monthly_savings,
            -1.0,
        )
    };

    Ok(GoalProjectionResult {
        current_savings,
        monthly_savings: average_monthly_savings,
        target_amount,
        months_to_goal,
    })
}

/// Legacy database signature retained for source compatibility. It is
/// intentionally disabled because transaction flows cannot establish a
/// current savings balance or a consent-authorized monthly average.
pub async fn goal_projection(
    _pool: &PgPool,
    _user_id: i64,
    _target_amount: f64,
) -> Result<GoalProjectionResult, sqlx::Error> {
    Err(sqlx::Error::Protocol(
        "goal projection requires explicit current savings and an authorized monthly-savings estimate".into(),
    ))
}
