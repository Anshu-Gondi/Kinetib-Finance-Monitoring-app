# Kinetib EMI and Financial Analytics Foundation — Slice 1

## Scope

This patch is the first implementation slice for the unified financial intelligence work. It is deliberately storage-independent: it does not add loan tables, mutate PostgreSQL/SQLite, create migrations, or wire CloudSync records yet.

Included:

- A pure Rust EMI/loan schedule domain in `kinetib_finance`.
- Integer minor-unit financial amounts and basis-point interest inputs.
- Separate rate behavior, calculation method, benchmark, APR disclosure, and optional user-entered rate resets.
- Bounded monthly schedules (1–600 installments; at most 38,400 bytes of installment records).
- 64-byte aligned installment records, with an exact-size unit test.
- User-entered, consent-filtered household impact inputs and confidence-aware results.
- `kinetib_app::emi` and analytics re-exports.
- Reuse of the existing analytics helpers while disabling misleading EMI inference from generic negative recurring transactions.
- Fail-closed treatment of insufficient history for income stability, savings and burn-rate calculations.
- Removal of the incorrect inference that transaction inflows/outflows are assets/liabilities for net-worth calculations.
- A typed goal-projection function that requires explicit savings balances, while retaining the old database signature as a fail-closed compatibility stub.
- Removal of the chatbot's automatic database-derived financial-history injection until the independent AI-context consent gate and typed Kernel snapshot are implemented.
- Removal of credit-score requirements from household affordability assessment. Joint-borrower income must be provided separately and explicitly.

## EMI input policy

Loan records are created from information deliberately entered by the user. This domain has no bank client, statement parser, scraping code, automatic EMI discovery, external financial-data fetch, or heuristic loan extraction.

Existing Kinetib transactions/budgets can be supplied to the household analytics API only by a trusted caller after the separate analytics consent has been verified. The new pure `HouseholdSnapshot` type cannot access storage by itself.

The following dimensions are distinct:

- Rate behavior: fixed or variable.
- Interest accrual method: simple, compound, reducing balance, add-on/flat, discounted upfront.
- Benchmark: none, prime, or user-defined.
- Cost disclosure: optional user-entered APR.
- Real rate: separately calculated only with a user-supplied inflation assumption.

APR is not an interest-accrual algorithm; prime is a benchmark. This first slice stores user-entered APR but does not derive APR/IRR from lender cash flows. Variable resets are manually entered and supported only for compound and reducing-balance methods in this slice. Compound-rate factors use bounded floating-point exponentiation; monetary balances and posted installment amounts use checked integer minor-unit arithmetic.

## Consent boundaries

Three permissions remain independent:

1. Financial analytics access to selected existing Kinetib records.
2. AI-provider context access to a derived financial snapshot.
3. CloudSync access to selected synchronized records.

Revoking any one must not imply revoking/granting another. The chatbot's previous unguarded DB prompt context has therefore been disabled. Until the trusted app/Kernel AI-context consent path exists, the compatibility context function returns an empty string. This is intentional privacy behavior, but temporarily removes automatic historic financial context from chatbot answers.

Important: the database-backed analytics functions in `analytics_engine::analytics_service` are not themselves a consent service. Active callers must only invoke them behind the trusted analytics-consent gate. That gate and the typed AI snapshot are next integration work.

## Performance limits

- Maximum schedule length: 600 installments.
- `Installment`: 64-byte size and 64-byte alignment, asserted by a unit test.
- Maximum installment vector payload: 38,400 bytes (600 × 64).
- No unbounded user-provided vectors are accepted for rate resets (maximum 24).
- Financial workflow scratch RAM target: 1–2 MiB; separate from the chatbot/LLM model runtime.
- Hot working-set target: 100 KiB.
- 5–15 µs hot-operation and 1–10 ms local-workflow targets are targets only. They are not claimed as benchmark results. Release-mode benchmarks across Windows, Linux, macOS, iOS and Android remain required.
- The 38,400-byte schedule buffer is a verified structural bound, not proof that all legacy database-backed analytics or chatbot workflows stay under 2 MiB. Those existing SQL analytics still need bounded aggregation/batching and measurement before the workflow-wide RAM target can be claimed.

`#[repr(u8)]` is used for stable compact enums. `#[repr(align(64))]` is limited to the installment record where its exact layout is tested; it is not applied indiscriminately to all structures.

## Not included yet

- PostgreSQL `emi_accounts`, installment, payment-allocation, rate-history or adjustment repositories/migrations.
- SQLite EMI persistence and local event outbox/inbox integration.
- Budget allocation and transaction linkage for installments.
- Payment recording, partial repayment, prepayment, missed-payment, schedule-recast and restructure workflows.
- Analytics consent persistence/enforcement in the active Kernel service path.
- Separate AI-context consent gate and typed analytics snapshot passed to the chatbot.
- Chat history IDs/revisions/persistence and chat CloudSync.
- EMI/budget/chat CloudSync record kinds, journal payload schemas, conflict semantics and bootstrap.
- New IPC commands or protocol changes.
- WSS gateway implementation/security hardening or platform listener implementations.
- Full conversion of all `analytics_engine` SQLx calls to compile-time macros. This patch does not claim workspace-wide SQLx macro-only compliance; its existing analytics queries still use runtime SQLx APIs and must be converted in a later schema-backed pass.

## Legacy boundaries

`kinetib_axum` is not modified and is not part of the active runtime. It remains legacy/disposable and may only be consulted as isolated reference material if specifically needed.

## Validation status

This patch applies cleanly to the uploaded source snapshot and passes `git diff --check`; its fixed-point annuity arithmetic was independently checked with a Python reference calculation. The supplied source snapshot contained two files over 999 lines (`analytics_service.rs` and chatbot `core/config.rs`); this patch splits both into submodules. A source scan after patch application found no Rust source file over 999 lines in the supplied snapshot. The assistant environment did not have `cargo`, `rustc`, or `rustfmt`, and the uploaded source snapshot omitted crate-local manifests. Therefore Rust compilation, Cargo tests, Clippy, rustfmt and cross-platform builds have **not** been run here. The apply helper adds the two required local path dependencies without overwriting an existing conflicting dependency.
