use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion};
use kinetib_finance::emi::{
    build_schedule, Installment, InterestMethod, LoanKind, LoanTerms, RateBehavior, RateBenchmark,
    MAX_INSTALLMENT_BUFFER_BYTES, MAX_TENURE_MONTHS,
};
use kinetib_finance::emi_recast::build_principal_prepayment_recast;
use std::mem::size_of;

fn reducing_balance_terms(tenure_months: u16) -> LoanTerms {
    LoanTerms {
        loan_kind: LoanKind::Personal,
        currency_code: *b"INR",
        minor_unit_exponent: 2,
        principal_minor: 25_000_000,
        annual_rate_bps: 1_250,
        apr_bps: None,
        rate_behavior: RateBehavior::Fixed,
        benchmark: RateBenchmark::None,
        interest_method: InterestMethod::ReducingBalance,
        compounds_per_year: 12,
        tenure_months,
        upfront_fee_minor: 0,
        monthly_fee_minor: 0,
        first_due_epoch_day: 20_000,
    }
}

fn bench_schedule_generation(c: &mut Criterion) {
    assert_eq!(size_of::<Installment>(), 64);
    assert_eq!(
        MAX_INSTALLMENT_BUFFER_BYTES,
        64 * MAX_TENURE_MONTHS as usize
    );
    assert!(MAX_INSTALLMENT_BUFFER_BYTES <= 3 * 1024 * 1024);

    let mut group = c.benchmark_group("emi_schedule_generation");
    for months in [1_u16, 12, 60, 360, 600] {
        let terms = reducing_balance_terms(months);
        group.bench_with_input(
            BenchmarkId::new("fixed_reducing_balance_months", months),
            &terms,
            |b, terms| {
                b.iter(|| {
                    let schedule = build_schedule(black_box(terms), black_box(&[]))
                        .expect("benchmark loan terms must remain valid");
                    assert_eq!(schedule.installments.len(), months as usize);
                    let logical_bytes = schedule.installments.len() * size_of::<Installment>();
                    assert!(logical_bytes <= MAX_INSTALLMENT_BUFFER_BYTES);
                    black_box(schedule)
                });
            },
        );
    }
    group.finish();
}

fn bench_principal_prepayment_recast(c: &mut Criterion) {
    let terms = reducing_balance_terms(600);
    let original = build_schedule(&terms, &[]).expect("benchmark terms must be valid");
    let effective_installment = 121_u16;
    let first_due_epoch_day =
        original.installments[(effective_installment - 1) as usize].due_epoch_day;
    c.bench_function(
        "emi_principal_prepayment_recast_480_remaining_months",
        |b| {
            b.iter(|| {
                let recast = build_principal_prepayment_recast(
                    black_box(&terms),
                    black_box(&[]),
                    black_box(18_000_000),
                    black_box(effective_installment),
                    black_box(first_due_epoch_day),
                )
                .expect("benchmark recast must remain valid");
                assert_eq!(recast.schedule.installments.len(), 480);
                assert_eq!(
                    recast.schedule.installments[0].number,
                    effective_installment
                );
                black_box(recast)
            });
        },
    );
}

fn bench_minor_unit_primitives(c: &mut Criterion) {
    let (principal, interest, fees, expected) = black_box((12_345_i64, 456_i64, 7_i64, 12_808_i64));
    c.bench_function("emi_minor_unit_checked_component_sum", |b| {
        b.iter(|| {
            let total = black_box(principal)
                .checked_add(black_box(interest))
                .and_then(|value| value.checked_add(black_box(fees)));
            black_box(total == Some(expected))
        });
    });
}

criterion_group!(
    benches,
    bench_schedule_generation,
    bench_principal_prepayment_recast,
    bench_minor_unit_primitives
);
criterion_main!(benches);
