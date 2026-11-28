#!/usr/bin/env python3
"""Disposable LocalOnly EMI persistence migration and invariant smoke test.

Run from any directory with:
    python3 scripts/validate_emi_persistence_sqlite.py

All work occurs in an in-memory SQLite database. No user database is opened.
"""
from pathlib import Path
import sqlite3, uuid
root=Path(__file__).resolve().parents[1] / 'kinetib_db_local' / 'migrations'
c=sqlite3.connect(':memory:')
c.row_factory=sqlite3.Row
c.execute('PRAGMA foreign_keys=ON')
for migration in sorted(root.glob('*.sql')):
    c.executescript(migration.read_text())
# baseline user and budget
c.execute("INSERT INTO local_users(email,password_hash,created_at_unix,display_name) VALUES('a@x.test','x',1,'A')")
uid=c.execute('SELECT id FROM local_users').fetchone()[0]
c.execute("INSERT INTO budget_allocations(user_id,category,amount_minor_units,period_start_unix,period_end_unix,is_active,created_at_unix,updated_at_unix,revision) VALUES(?,?,?,?,?,?,?,?,1)",(uid,'loan',100000,0,9999999999,1,1,1))
bid=c.execute('SELECT id FROM budget_allocations').fetchone()[0]
# transaction is negative for an expense; local trigger provides a stable UUID
c.execute("INSERT INTO transactions(user_id,name,price,description,datetime,category,is_recurring,recurring_frequency,receipt_url) VALUES(?,?,?,?,?,?,?,?,NULL)",(uid,'EMI payment',-50.0,'explicit payment',1000,'loan',0,None))
tx=c.execute('SELECT id,sync_id,revision FROM transactions').fetchone()
assert tx['sync_id'] and len(tx['sync_id'])==36 and tx['revision']>=1
print('PASS local transaction stable UUID:',tx['sync_id'])
# Match the Rust repository write path: supply a UUID before INSERT so RETURNING
# can observe it, then increment the revision in the UPDATE itself so RETURNING
# sees exactly one increment instead of relying on an AFTER-trigger side effect.
explicit_tx_id = str(uuid.uuid4())
c.execute("INSERT INTO transactions(user_id,name,price,description,datetime,category,is_recurring,recurring_frequency,receipt_url,sync_id) VALUES(?,?,?,?,?,?,?,?,NULL,?)",(uid,'Explicit UUID transaction',-10.0,'explicit stable identity',1001,'loan',0,None,explicit_tx_id))
explicit_row = c.execute('SELECT sync_id,revision FROM transactions WHERE sync_id=?',(explicit_tx_id,)).fetchone()
assert explicit_row['sync_id'] == explicit_tx_id and explicit_row['revision'] == 1
c.execute('UPDATE transactions SET revision=revision+1, description=? WHERE sync_id=? AND user_id=?',('revision update',explicit_tx_id,uid))
updated_identity = c.execute('SELECT sync_id,revision FROM transactions WHERE sync_id=?',(explicit_tx_id,)).fetchone()
assert updated_identity['sync_id'] == explicit_tx_id and updated_identity['revision'] == 2
print('PASS LocalOnly explicit UUID insert and single-step revision update')
# account and one installment; explicit INR 2-decimal values
account_id=str(uuid.uuid4()); installment_id=str(uuid.uuid4())
create_hash = bytes(range(32))
c.execute("""INSERT INTO emi_accounts(user_id,sync_id,create_request_hash,loan_kind,currency_code,minor_unit_exponent,principal_minor,annual_rate_bps,apr_bps,rate_behavior,benchmark,interest_method,compounds_per_year,tenure_months,upfront_fee_minor,monthly_fee_minor,first_due_epoch_day,created_at_unix,updated_at_unix) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)""",(uid,account_id,create_hash,1,'INR',2,4500,1000,None,1,0,1,12,1,0,0,1,1,1))
# Repository retry path: same operation UUID + same fingerprint is accepted once.
c.execute("""INSERT INTO emi_accounts(user_id,sync_id,create_request_hash,loan_kind,currency_code,minor_unit_exponent,principal_minor,annual_rate_bps,apr_bps,rate_behavior,benchmark,interest_method,compounds_per_year,tenure_months,upfront_fee_minor,monthly_fee_minor,first_due_epoch_day,created_at_unix,updated_at_unix) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(user_id,sync_id) DO NOTHING""",(uid,account_id,create_hash,1,'INR',2,4500,1000,None,1,0,1,12,1,0,0,1,2,2))
existing_hash=c.execute('SELECT create_request_hash FROM emi_accounts WHERE user_id=? AND sync_id=?',(uid,account_id)).fetchone()[0]
assert existing_hash == create_hash
assert c.execute('SELECT COUNT(*) FROM emi_accounts WHERE user_id=? AND sync_id=?',(uid,account_id)).fetchone()[0] == 1
changed_hash = bytes(reversed(range(32)))
c.execute("""INSERT INTO emi_accounts(user_id,sync_id,create_request_hash,loan_kind,currency_code,minor_unit_exponent,principal_minor,annual_rate_bps,apr_bps,rate_behavior,benchmark,interest_method,compounds_per_year,tenure_months,upfront_fee_minor,monthly_fee_minor,first_due_epoch_day,created_at_unix,updated_at_unix) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(user_id,sync_id) DO NOTHING""",(uid,account_id,changed_hash,1,'INR',2,4500,1000,None,1,0,1,12,1,0,0,1,3,3))
assert c.execute('SELECT create_request_hash FROM emi_accounts WHERE user_id=? AND sync_id=?',(uid,account_id)).fetchone()[0] != changed_hash
print('PASS EMI account create replay fingerprint and payload-conflict detection')
acc=c.execute('SELECT id,revision FROM emi_accounts WHERE sync_id=?',(account_id,)).fetchone()
installment_num=1
c.execute("""INSERT INTO emi_installments(user_id,account_id,sync_id,schedule_revision,installment_number,due_epoch_day,annual_rate_bps,principal_due_minor,interest_due_minor,fees_due_minor,total_due_minor,remaining_principal_minor,created_at_unix,updated_at_unix) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)""",(uid,acc['id'],installment_id,1,1,1,1000,4500,500,0,5000,0,1,1))
iid=c.execute('SELECT id FROM emi_installments WHERE sync_id=?',(installment_id,)).fetchone()[0]
# confirm full source amount of 5000 minor units against -50.00 transaction
c.execute("INSERT INTO emi_payment_sources(user_id,transaction_sync_id,currency_code,minor_unit_exponent,source_amount_minor,confirmed_at_unix) VALUES(?,?,?,?,?,?)",(uid,tx['sync_id'],'INR',2,5000,1001))
# first partial allocation 2500, then second 2500 on same transaction
alloc1=str(uuid.uuid4())
c.execute("""INSERT INTO emi_payment_allocations(allocation_id,user_id,account_id,installment_id,transaction_sync_id,allocation_kind,effective_installment,amount_minor,principal_paid_minor,interest_paid_minor,fees_paid_minor,created_at_unix) VALUES(?,?,?,?,?,'installment',?,?,?,?,?,?)""",(alloc1,uid,acc['id'],iid,tx['sync_id'],1,2250,2025,225,0,1002))
alloc2=str(uuid.uuid4())
c.execute("""INSERT INTO emi_payment_allocations(allocation_id,user_id,account_id,installment_id,transaction_sync_id,allocation_kind,effective_installment,amount_minor,principal_paid_minor,interest_paid_minor,fees_paid_minor,created_at_unix) VALUES(?,?,?,?,?,'installment',?,?,?,?,?,?)""",(alloc2,uid,acc['id'],iid,tx['sync_id'],1,2250,2025,225,0,1003))
# reject third allocation against fully consumed installment/source
try:
 c.execute("""INSERT INTO emi_payment_allocations(allocation_id,user_id,account_id,installment_id,transaction_sync_id,allocation_kind,effective_installment,amount_minor,principal_paid_minor,interest_paid_minor,fees_paid_minor,created_at_unix) VALUES(?,?,?,?,?,'installment',?,?,?,?,?,?)""",(str(uuid.uuid4()),uid,acc['id'],iid,tx['sync_id'],1,501,451,50,0,1004))
 raise AssertionError('over-allocation was accepted')
except sqlite3.IntegrityError:
 print('PASS over-allocation rejected')
# Budget commitment uses the same INSERT/UPSERT predicate as the Rust repository.
# The first request inserts revision 1. A retry after a lost response returns no
# write row, then the repository's exact-payload read validates it without bumping
# the revision. Reusing the same request shape with another payload is rejected.
commitment_upsert = """INSERT INTO emi_budget_commitments
 (user_id,account_id,installment_id,budget_id,currency_code,minor_unit_exponent,amount_minor,updated_at_unix)
 SELECT ?1,a.id,i.id,?4,?5,?6,i.total_due_minor,?8
 FROM emi_accounts a
 JOIN emi_installments i ON i.user_id=a.user_id AND i.account_id=a.id
 JOIN budget_allocations b ON b.user_id=a.user_id AND b.id=?4 AND b.is_active=1
 WHERE a.user_id=?1 AND a.sync_id=?2 AND i.sync_id=?3 AND i.is_active=1
   AND a.currency_code=?5 AND a.minor_unit_exponent=?6 AND ?6=2
 ON CONFLICT(installment_id) DO UPDATE SET
   budget_id=excluded.budget_id,currency_code=excluded.currency_code,
   minor_unit_exponent=excluded.minor_unit_exponent,amount_minor=excluded.amount_minor,
   is_active=1,revision=emi_budget_commitments.revision+1,
   updated_at_unix=excluded.updated_at_unix
 WHERE ?7 IS NOT NULL AND emi_budget_commitments.revision=?7
 RETURNING installment_id"""
commitment_params=(uid,account_id,installment_id,bid,'INR',2,None,1004)
first_commitment=c.execute(commitment_upsert,commitment_params).fetchone()
assert first_commitment is not None
commitment_retry=c.execute(commitment_upsert,commitment_params).fetchone()
assert commitment_retry is None
commitment_read=c.execute("""SELECT c.budget_id,c.currency_code,c.minor_unit_exponent,c.amount_minor,
      i.total_due_minor AS expected_amount_minor,c.revision,c.updated_at_unix,c.is_active
      FROM emi_budget_commitments c JOIN emi_accounts a ON a.user_id=c.user_id AND a.id=c.account_id
      JOIN emi_installments i ON i.user_id=c.user_id AND i.id=c.installment_id
      WHERE c.user_id=? AND a.sync_id=? AND i.sync_id=?""",(uid,account_id,installment_id)).fetchone()
assert commitment_read['budget_id']==bid and commitment_read['currency_code']=='INR'
assert commitment_read['minor_unit_exponent']==2
assert commitment_read['amount_minor']==commitment_read['expected_amount_minor']==5000
assert commitment_read['revision']==1 and commitment_read['updated_at_unix']==1004 and commitment_read['is_active']==1
assert c.execute('SELECT COUNT(*) FROM emi_budget_commitments WHERE installment_id=?',(iid,)).fetchone()[0]==1
print('PASS exact budget commitment replay without revision increment')
planned=c.execute("""SELECT COALESCE(SUM(MAX(c.amount_minor - (COALESCE((SELECT SUM(a.amount_minor) FROM emi_payment_allocations a WHERE a.user_id=c.user_id AND a.installment_id=i.id),0) - COALESCE((SELECT SUM(r.amount_minor) FROM emi_payment_allocation_reversals r JOIN emi_payment_allocations a USING(allocation_id) WHERE a.user_id=c.user_id AND a.installment_id=i.id),0)),0)),0) FROM emi_budget_commitments c JOIN emi_installments i ON i.user_id=c.user_id AND i.id=c.installment_id WHERE c.user_id=? AND c.budget_id=? AND c.is_active=1 AND i.is_active=1 AND i.due_epoch_day*86400>=0 AND i.due_epoch_day*86400<=9999999999""",(uid,bid)).fetchone()[0]
assert planned==500,planned
print('PASS outstanding planned budget commitment:',planned)
# reverse component-specific amount and verify planned commitment returns 750
rev=str(uuid.uuid4())
c.execute('INSERT INTO emi_payment_allocation_reversals(reversal_id,user_id,allocation_id,amount_minor,principal_reversed_minor,interest_reversed_minor,fees_reversed_minor,"reason",created_at_unix) VALUES(?,?,?,?,?,?,?,?,?)',(rev,uid,alloc1,250,225,25,0,'bank reversal',1005))
try:
 c.execute('INSERT INTO emi_payment_allocation_reversals(reversal_id,user_id,allocation_id,amount_minor,principal_reversed_minor,interest_reversed_minor,fees_reversed_minor,"reason",created_at_unix) VALUES(?,?,?,?,?,?,?,?,?)',(str(uuid.uuid4()),uid,alloc1,2500,2250,250,0,'too much',1006))
 raise AssertionError('over-reversal accepted')
except sqlite3.IntegrityError:
 print('PASS over-reversal rejected')
planned2=c.execute("""SELECT COALESCE(SUM(MAX(c.amount_minor - (COALESCE((SELECT SUM(a.amount_minor) FROM emi_payment_allocations a WHERE a.user_id=c.user_id AND a.installment_id=i.id),0) - COALESCE((SELECT SUM(r.amount_minor) FROM emi_payment_allocation_reversals r JOIN emi_payment_allocations a USING(allocation_id) WHERE a.user_id=c.user_id AND a.installment_id=i.id),0)),0)),0) FROM emi_budget_commitments c JOIN emi_installments i ON i.user_id=c.user_id AND i.id=c.installment_id WHERE c.user_id=? AND c.budget_id=? AND c.is_active=1 AND i.is_active=1 AND i.due_epoch_day*86400>=0 AND i.due_epoch_day*86400<=9999999999""",(uid,bid)).fetchone()[0]
assert planned2==750,planned2
print('PASS reversal restores unpaid planned commitment:',planned2)
# Exercise the budget-list projection itself: actual transaction spend remains
# separate, while only the still-unpaid EMI obligation reduces available funds.
budget_projection = c.execute("""
SELECT b.amount_minor_units,
       CAST(COALESCE((SELECT SUM(CAST(ROUND(ABS(t.price)*100.0) AS INTEGER))
                      FROM transactions t
                      WHERE t.user_id=b.user_id AND t.price<0
                        AND t.datetime>=b.period_start_unix
                        AND (b.period_end_unix IS NULL OR t.datetime<=b.period_end_unix)
                        AND (b.category='Overall' OR t.category=b.category)),0) AS INTEGER) AS spent_minor_units,
       CAST(COALESCE((
           SELECT SUM(MAX(c.amount_minor
               - (COALESCE((SELECT SUM(a.amount_minor) FROM emi_payment_allocations a
                            WHERE a.user_id=c.user_id AND a.installment_id=i.id),0)
                  - COALESCE((SELECT SUM(r.amount_minor) FROM emi_payment_allocation_reversals r
                              JOIN emi_payment_allocations ra USING(allocation_id)
                              WHERE ra.user_id=c.user_id AND ra.installment_id=i.id),0)),0))
           FROM emi_budget_commitments c
           JOIN emi_installments i ON i.user_id=c.user_id AND i.id=c.installment_id
           WHERE c.user_id=b.user_id AND c.budget_id=b.id AND c.is_active=1 AND i.is_active=1
             AND i.due_epoch_day*86400>=b.period_start_unix
             AND (b.period_end_unix IS NULL OR i.due_epoch_day*86400<=b.period_end_unix)
       ),0) AS INTEGER) AS planned_commitment_minor_units
FROM budget_allocations b WHERE b.user_id=? AND b.id=?""",(uid,bid)).fetchone()
actual_spend = budget_projection['spent_minor_units']
planned_remaining = budget_projection['planned_commitment_minor_units']
committed = actual_spend + planned_remaining
remaining = max(0, budget_projection['amount_minor_units'] - committed)
assert actual_spend == 6000, actual_spend
assert planned_remaining == 750, planned_remaining
assert committed == 6750, committed
assert remaining == 93250, remaining
print('PASS budget equation: limit 100000 - actual 6000 - planned 750 = remaining 93250')
print('integrity:',c.execute('PRAGMA integrity_check').fetchone()[0])
assert not c.execute('PRAGMA foreign_key_check').fetchall()
print('PASS foreign_key_check')
# Exact allocation replay is idempotent and a changed payload cannot reuse its key.
c.execute("""INSERT INTO emi_payment_allocations(allocation_id,user_id,account_id,installment_id,transaction_sync_id,allocation_kind,effective_installment,amount_minor,principal_paid_minor,interest_paid_minor,fees_paid_minor,created_at_unix) VALUES(?,?,?,?,?,'installment',?,?,?,?,?,?)""",(alloc1,uid,acc['id'],iid,tx['sync_id'],1,2250,2025,225,0,1002))
assert c.execute('SELECT COUNT(*) FROM emi_payment_allocations WHERE allocation_id=?',(alloc1,)).fetchone()[0] == 1
print('PASS exact payment allocation replay is idempotent')
try:
 c.execute("""INSERT INTO emi_payment_allocations(allocation_id,user_id,account_id,installment_id,transaction_sync_id,allocation_kind,effective_installment,amount_minor,principal_paid_minor,interest_paid_minor,fees_paid_minor,created_at_unix) VALUES(?,?,?,?,?,'installment',?,?,?,?,?,?)""",(alloc1,uid,acc['id'],iid,tx['sync_id'],1,2000,1800,200,0,1002))
 raise AssertionError('allocation key reuse with different payload accepted')
except sqlite3.IntegrityError:
 print('PASS changed allocation payload rejected')
# A reversal with the same request ID is idempotent.
c.execute('INSERT INTO emi_payment_allocation_reversals(reversal_id,user_id,allocation_id,amount_minor,principal_reversed_minor,interest_reversed_minor,fees_reversed_minor,"reason",created_at_unix) VALUES(?,?,?,?,?,?,?,?,?)',(rev,uid,alloc1,250,225,25,0,'bank reversal',1005))
assert c.execute('SELECT COUNT(*) FROM emi_payment_allocation_reversals WHERE reversal_id=?',(rev,)).fetchone()[0] == 1
print('PASS exact reversal replay is idempotent')
# A budget cannot mix EMI commitment currencies, and a 3-decimal EMI cannot
# be linked to the existing 2-decimal budget representation.
account_usd=str(uuid.uuid4()); installment_usd=str(uuid.uuid4())
c.execute("""INSERT INTO emi_accounts(user_id,sync_id,create_request_hash,loan_kind,currency_code,minor_unit_exponent,principal_minor,annual_rate_bps,apr_bps,rate_behavior,benchmark,interest_method,compounds_per_year,tenure_months,upfront_fee_minor,monthly_fee_minor,first_due_epoch_day,created_at_unix,updated_at_unix) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)""",(uid,account_usd,bytes(32),1,'USD',2,10000,1000,None,1,0,1,12,1,0,0,1,1,1))
acc_usd=c.execute('SELECT id FROM emi_accounts WHERE sync_id=?',(account_usd,)).fetchone()[0]
c.execute("""INSERT INTO emi_installments(user_id,account_id,sync_id,schedule_revision,installment_number,due_epoch_day,annual_rate_bps,principal_due_minor,interest_due_minor,fees_due_minor,total_due_minor,remaining_principal_minor,created_at_unix,updated_at_unix) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)""",(uid,acc_usd,installment_usd,1,1,1,1000,10000,0,0,10000,0,1,1))
iid_usd=c.execute('SELECT id FROM emi_installments WHERE sync_id=?',(installment_usd,)).fetchone()[0]
try:
 c.execute('INSERT INTO emi_budget_commitments(user_id,account_id,installment_id,budget_id,currency_code,minor_unit_exponent,amount_minor,updated_at_unix) VALUES(?,?,?,?,?,?,?,?)',(uid,acc_usd,iid_usd,bid,'USD',2,10000,1006))
 raise AssertionError('mixed budget currency was accepted')
except sqlite3.IntegrityError:
 print('PASS mixed budget commitment currency rejected')
account_jpy=str(uuid.uuid4()); installment_jpy=str(uuid.uuid4())
c.execute("""INSERT INTO emi_accounts(user_id,sync_id,create_request_hash,loan_kind,currency_code,minor_unit_exponent,principal_minor,annual_rate_bps,apr_bps,rate_behavior,benchmark,interest_method,compounds_per_year,tenure_months,upfront_fee_minor,monthly_fee_minor,first_due_epoch_day,created_at_unix,updated_at_unix) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)""",(uid,account_jpy,bytes(32),1,'JPY',0,10000,1000,None,1,0,1,12,1,0,0,1,1,1))
acc_jpy=c.execute('SELECT id FROM emi_accounts WHERE sync_id=?',(account_jpy,)).fetchone()[0]
c.execute("""INSERT INTO emi_installments(user_id,account_id,sync_id,schedule_revision,installment_number,due_epoch_day,annual_rate_bps,principal_due_minor,interest_due_minor,fees_due_minor,total_due_minor,remaining_principal_minor,created_at_unix,updated_at_unix) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)""",(uid,acc_jpy,installment_jpy,1,1,1,1000,10000,0,0,10000,0,1,1))
iid_jpy=c.execute('SELECT id FROM emi_installments WHERE sync_id=?',(installment_jpy,)).fetchone()[0]
try:
 c.execute('INSERT INTO emi_budget_commitments(user_id,account_id,installment_id,budget_id,currency_code,minor_unit_exponent,amount_minor,updated_at_unix) VALUES(?,?,?,?,?,?,?,?)',(uid,acc_jpy,iid_jpy,bid,'JPY',0,10000,1007))
 raise AssertionError('non-2-decimal EMI budget link was accepted')
except sqlite3.IntegrityError:
 print('PASS non-2-decimal EMI budget linkage rejected')
# A transaction used as a confirmed payment source cannot be edited to a new amount.
try:
 c.execute('UPDATE transactions SET price=-60.0 WHERE id=?',(tx['id'],))
 raise AssertionError('linked transaction amount edit accepted')
except sqlite3.IntegrityError:
 print('PASS linked payment transaction amount protected')
print('PASS local EMI extended integrity checks')

# Phase 2B recast audit snapshot: capture all principal paid/reversed amounts
# which form the outstanding-principal basis. Once captured, principal cannot
# be reversed independently; interest-only reversals remain permitted.
schedule_revision_id = str(uuid.uuid4())
initial_request_id = str(uuid.uuid4())
c.execute("""INSERT INTO emi_schedule_revisions
    (revision_id,user_id,account_id,schedule_revision,request_id,change_kind,
     effective_installment,principal_basis_minor,tenure_months,first_due_epoch_day,recorded_at_unix)
    VALUES(?,?,?,?,?,'initial',1,4500,1,1,1010)""",
    (schedule_revision_id,uid,acc['id'],1,initial_request_id))
for allocation_id in (alloc1, alloc2):
    allocation = c.execute("SELECT principal_paid_minor FROM emi_payment_allocations WHERE allocation_id=?", (allocation_id,)).fetchone()
    reversed_principal = c.execute("SELECT COALESCE(SUM(principal_reversed_minor),0) FROM emi_payment_allocation_reversals WHERE allocation_id=?", (allocation_id,)).fetchone()[0]
    paid = allocation['principal_paid_minor']
    c.execute("""INSERT INTO emi_schedule_recast_basis_allocations
        (user_id,account_id,schedule_revision,allocation_id,principal_paid_minor,principal_reversed_minor,net_principal_minor)
        VALUES(?,?,?,?,?,?,?)""",
        (uid,acc['id'],1,allocation_id,paid,reversed_principal,paid-reversed_principal))
basis_sum = c.execute("SELECT COALESCE(SUM(net_principal_minor),0) FROM emi_schedule_recast_basis_allocations WHERE user_id=? AND account_id=? AND schedule_revision=1", (uid,acc['id'])).fetchone()[0]
principal_paid_net = c.execute("""SELECT COALESCE(SUM(a.principal_paid_minor),0)-COALESCE((
    SELECT SUM(r.principal_reversed_minor) FROM emi_payment_allocation_reversals r
    JOIN emi_payment_allocations x ON x.allocation_id=r.allocation_id
    WHERE x.user_id=? AND x.account_id=?),0)
    FROM emi_payment_allocations a WHERE a.user_id=? AND a.account_id=?""", (uid,acc['id'],uid,acc['id'])).fetchone()[0]
assert basis_sum == principal_paid_net == 3825, (basis_sum,principal_paid_net)
print('PASS immutable principal-basis snapshot reconciles: ', basis_sum)
try:
    c.execute('INSERT INTO emi_payment_allocation_reversals(reversal_id,user_id,allocation_id,amount_minor,principal_reversed_minor,interest_reversed_minor,fees_reversed_minor,reason,created_at_unix) VALUES(?,?,?,?,?,?,?,?,?)',
        (str(uuid.uuid4()),uid,alloc2,1,1,0,0,'must not invalidate recast basis',1011))
    raise AssertionError('principal reversal invalidating a recast basis was accepted')
except sqlite3.IntegrityError:
    print('PASS principal reversal against captured recast basis rejected')
# Non-principal reversals do not change the schedule's outstanding principal.
c.execute('INSERT INTO emi_payment_allocation_reversals(reversal_id,user_id,allocation_id,amount_minor,principal_reversed_minor,interest_reversed_minor,fees_reversed_minor,reason,created_at_unix) VALUES(?,?,?,?,?,?,?,?,?)',
    (str(uuid.uuid4()),uid,alloc2,1,0,1,0,'interest-only reversal',1012))
assert c.execute('SELECT COALESCE(SUM(principal_reversed_minor),0) FROM emi_payment_allocation_reversals WHERE allocation_id=?',(alloc2,)).fetchone()[0] == 0
print('PASS interest-only reversal remains permitted after recast')
try:
    c.execute('UPDATE emi_schedule_recast_basis_allocations SET net_principal_minor=0 WHERE user_id=? AND allocation_id=?',(uid,alloc1))
    raise AssertionError('recast basis update was accepted')
except sqlite3.IntegrityError:
    print('PASS recast principal-basis snapshot is append-only')
try:
    c.execute('DELETE FROM emi_schedule_recast_basis_allocations WHERE user_id=? AND allocation_id=?',(uid,alloc1))
    raise AssertionError('recast basis delete was accepted')
except sqlite3.IntegrityError:
    print('PASS recast principal-basis snapshot cannot be deleted')
try:
    c.execute("""INSERT INTO emi_schedule_revisions
        (revision_id,user_id,account_id,schedule_revision,request_id,change_kind,
         effective_installment,principal_basis_minor,tenure_months,first_due_epoch_day,recorded_at_unix)
        VALUES(?,?,?,?,?,'prepayment',1,675,1,1,1013)""",
        (str(uuid.uuid4()),uid,acc['id'],2,str(uuid.uuid4())))
    raise AssertionError('prepayment schedule revision without request fingerprint/source allocation was accepted')
except sqlite3.IntegrityError:
    print('PASS prepayment revision requires its immutable request and source-allocation audit')

# Exercise the Phase 2B replacement ordering and budget remap using a separate
# LocalOnly account with two unpaid installments and an explicit principal
# prepayment. This mirrors the repository transaction without using app data.
recast_account_sync = str(uuid.uuid4())
recast_initial_request = str(uuid.uuid4())
recast_account_hash = bytes([0x31]) * 32
c.execute("""INSERT INTO emi_accounts
    (user_id,sync_id,create_request_hash,loan_kind,currency_code,minor_unit_exponent,
     principal_minor,annual_rate_bps,apr_bps,rate_behavior,benchmark,interest_method,
     compounds_per_year,tenure_months,upfront_fee_minor,monthly_fee_minor,
     first_due_epoch_day,created_at_unix,updated_at_unix)
    VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)""",
    (uid,recast_account_sync,recast_account_hash,1,'INR',2,100000,0,None,1,0,1,12,2,0,0,20,1020,1020))
recast_account_id=c.execute('SELECT id FROM emi_accounts WHERE sync_id=?',(recast_account_sync,)).fetchone()[0]
c.execute("""INSERT INTO emi_schedule_revisions
    (revision_id,user_id,account_id,schedule_revision,request_id,change_kind,
     effective_installment,principal_basis_minor,tenure_months,first_due_epoch_day,recorded_at_unix)
    VALUES(?,?,?,?,?,'initial',1,100000,2,20,1020)""",
    (str(uuid.uuid4()),uid,recast_account_id,1,recast_initial_request))
old_installments=[]
for number, principal, remaining in ((1,50000,50000),(2,50000,0)):
    sync_id=str(uuid.uuid4())
    c.execute("""INSERT INTO emi_installments
        (user_id,account_id,sync_id,schedule_revision,installment_number,due_epoch_day,
         annual_rate_bps,principal_due_minor,interest_due_minor,fees_due_minor,total_due_minor,
         remaining_principal_minor,created_at_unix,updated_at_unix)
        VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)""",
        (uid,recast_account_id,sync_id,1,number,20+(number-1)*30,0,principal,0,0,principal,remaining,1020,1020))
    installment_id=c.execute('SELECT id FROM emi_installments WHERE sync_id=?',(sync_id,)).fetchone()[0]
    old_installments.append((number, sync_id, installment_id))
    c.execute("""INSERT INTO emi_budget_commitments
        (user_id,account_id,installment_id,budget_id,currency_code,minor_unit_exponent,amount_minor,updated_at_unix)
        VALUES(?,?,?,?,?,?,?,?)""",
        (uid,recast_account_id,installment_id,bid,'INR',2,principal,1020))
prepayment_tx_sync=str(uuid.uuid4())
c.execute("""INSERT INTO transactions
    (user_id,name,price,description,datetime,category,is_recurring,recurring_frequency,receipt_url,sync_id)
    VALUES(?,?,?,?,?,?,0,NULL,NULL,?)""",
    (uid,'Explicit principal prepayment',-100.0,'Phase 2B fixture',1021,'loan',prepayment_tx_sync))
c.execute("INSERT INTO emi_payment_sources(user_id,transaction_sync_id,currency_code,minor_unit_exponent,source_amount_minor,confirmed_at_unix) VALUES(?,?,?,?,?,?)",
    (uid,prepayment_tx_sync,'INR',2,10000,1021))
prepayment_allocation=str(uuid.uuid4())
c.execute("""INSERT INTO emi_payment_allocations
    (allocation_id,user_id,account_id,installment_id,transaction_sync_id,allocation_kind,
     effective_installment,amount_minor,principal_paid_minor,interest_paid_minor,fees_paid_minor,created_at_unix)
    VALUES(?,?,?,?,?,'principal_prepayment',1,10000,10000,0,0,1021)""",
    (prepayment_allocation,uid,recast_account_id,None,prepayment_tx_sync))
assert c.execute('SELECT COUNT(*) FROM emi_principal_adjustments WHERE allocation_id=?',(prepayment_allocation,)).fetchone()[0] == 1
recast_request_id=str(uuid.uuid4())
recast_request_hash=bytes([0xAB])*32
new_schedule_revision=2
principal_basis=90000
c.execute("""INSERT INTO emi_schedule_revisions
    (revision_id,user_id,account_id,schedule_revision,request_id,change_kind,
     effective_installment,principal_basis_minor,tenure_months,first_due_epoch_day,
     recorded_at_unix,request_hash,source_allocation_id)
    VALUES(?,?,?,?,?,'prepayment',1,90000,2,20,1022,?,?)""",
    (str(uuid.uuid4()),uid,recast_account_id,new_schedule_revision,recast_request_id,
     recast_request_hash,prepayment_allocation))
c.execute("""INSERT INTO emi_schedule_recast_basis_allocations
    (user_id,account_id,schedule_revision,allocation_id,principal_paid_minor,principal_reversed_minor,net_principal_minor)
    SELECT a.user_id,a.account_id,?,a.allocation_id,a.principal_paid_minor,
           COALESCE(SUM(r.principal_reversed_minor),0),
           a.principal_paid_minor-COALESCE(SUM(r.principal_reversed_minor),0)
      FROM emi_payment_allocations a LEFT JOIN emi_payment_allocation_reversals r
        ON r.user_id=a.user_id AND r.allocation_id=a.allocation_id
     WHERE a.user_id=? AND a.account_id=? AND a.principal_paid_minor>0
     GROUP BY a.user_id,a.account_id,a.allocation_id,a.principal_paid_minor""",
    (new_schedule_revision,uid,recast_account_id))
recast_basis_total=c.execute("SELECT COALESCE(SUM(net_principal_minor),0) FROM emi_schedule_recast_basis_allocations WHERE user_id=? AND account_id=? AND schedule_revision=?",
    (uid,recast_account_id,new_schedule_revision)).fetchone()[0]
assert recast_basis_total == 10000
for number, _, _ in old_installments:
    new_id=str(uuid.uuid4())
    new_principal=45000
    new_remaining=45000 if number == 1 else 0
    c.execute("""INSERT INTO emi_installments
        (user_id,account_id,sync_id,schedule_revision,installment_number,due_epoch_day,
         annual_rate_bps,principal_due_minor,interest_due_minor,fees_due_minor,total_due_minor,
         remaining_principal_minor,created_at_unix,updated_at_unix)
        VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)""",
        (uid,recast_account_id,new_id,new_schedule_revision,number,20+(number-1)*30,0,new_principal,0,0,new_principal,new_remaining,1022,1022))
# Remap each prior active budget commitment by stable installment number.
c.execute("""INSERT INTO emi_budget_commitments
    (user_id,account_id,installment_id,budget_id,currency_code,minor_unit_exponent,amount_minor,is_active,revision,updated_at_unix)
    SELECT old_c.user_id,old_c.account_id,new_i.id,old_c.budget_id,old_c.currency_code,
           old_c.minor_unit_exponent,new_i.total_due_minor,1,1,1022
      FROM emi_budget_commitments old_c
      JOIN emi_installments old_i ON old_i.user_id=old_c.user_id AND old_i.id=old_c.installment_id
      JOIN emi_installments new_i ON new_i.user_id=old_i.user_id AND new_i.account_id=old_i.account_id
       AND new_i.schedule_revision=? AND new_i.installment_number=old_i.installment_number AND new_i.is_active=1
     WHERE old_c.user_id=? AND old_c.account_id=? AND old_i.schedule_revision=?
       AND old_i.installment_number>=1 AND old_i.is_active=1 AND old_c.is_active=1""",
    (new_schedule_revision,uid,recast_account_id,1))
c.execute("""UPDATE emi_budget_commitments SET is_active=0,revision=revision+1,updated_at_unix=MAX(updated_at_unix,1022)
     WHERE user_id=? AND account_id=? AND is_active=1 AND installment_id IN
       (SELECT id FROM emi_installments WHERE user_id=? AND account_id=? AND schedule_revision=1 AND installment_number>=1 AND is_active=1)""",
    (uid,recast_account_id,uid,recast_account_id))
c.execute("""UPDATE emi_installments SET is_active=0,updated_at_unix=MAX(updated_at_unix,1022)
     WHERE user_id=? AND account_id=? AND schedule_revision=1 AND installment_number>=1 AND is_active=1""",
    (uid,recast_account_id))
c.execute("UPDATE emi_accounts SET schedule_revision=2,annual_rate_bps=0,first_due_epoch_day=20,updated_at_unix=1022 WHERE user_id=? AND id=?",
    (uid,recast_account_id))
active_new=c.execute("""SELECT COUNT(*) FROM emi_budget_commitments c JOIN emi_installments i
    ON i.user_id=c.user_id AND i.id=c.installment_id
    WHERE c.user_id=? AND c.account_id=? AND c.is_active=1 AND i.is_active=1 AND i.schedule_revision=2""",
    (uid,recast_account_id)).fetchone()[0]
old_active=c.execute("SELECT COUNT(*) FROM emi_budget_commitments WHERE user_id=? AND account_id=? AND is_active=1 AND installment_id IN (?,?)",
    (uid,recast_account_id,old_installments[0][2],old_installments[1][2])).fetchone()[0]
new_plan=c.execute("""SELECT COALESCE(SUM(c.amount_minor),0) FROM emi_budget_commitments c JOIN emi_installments i
    ON i.user_id=c.user_id AND i.id=c.installment_id WHERE c.user_id=? AND c.account_id=?
    AND c.is_active=1 AND i.is_active=1 AND i.schedule_revision=2""",
    (uid,recast_account_id)).fetchone()[0]
assert active_new == 2 and old_active == 0 and new_plan == 90000, (active_new,old_active,new_plan)
print('PASS Phase 2B schedule replacement remaps active budgets by stable installment number')
# A later budget assignment referencing the deactivated installment must not be
# inserted by the LocalOnly SELECT/UPSERT target predicate.
stale_assignment=c.execute("""INSERT INTO emi_budget_commitments
    (user_id,account_id,installment_id,budget_id,currency_code,minor_unit_exponent,amount_minor,updated_at_unix)
    SELECT ?1,a.id,i.id,?4,?5,?6,i.total_due_minor,?8 FROM emi_accounts a
    JOIN emi_installments i ON i.user_id=a.user_id AND i.account_id=a.id
    JOIN budget_allocations b ON b.user_id=a.user_id AND b.id=?4 AND b.is_active=1
    WHERE a.user_id=?1 AND a.sync_id=?2 AND i.sync_id=?3 AND i.is_active=1
      AND a.currency_code=?5 AND a.minor_unit_exponent=?6 AND ?6=2
    ON CONFLICT(installment_id) DO UPDATE SET budget_id=excluded.budget_id
    WHERE ?7 IS NOT NULL AND emi_budget_commitments.revision=?7 RETURNING installment_id""",
    (uid,recast_account_sync,old_installments[0][1],bid,'INR',2,1,1023)).fetchone()
assert stale_assignment is None
print('PASS stale budget assignment to replaced installment is rejected')

# Compile the literal SQL statements used by the SQLite repository and budget
# adapters. These checks do not replace SQLx offline metadata preparation.
import re
source_files = [
    root.parent / 'src' / 'emi.rs',
    root.parent / 'src' / 'emi' / 'recast.rs',
    root.parent / 'src' / 'transactions.rs',
    root.parent / 'src' / 'budgets.rs',
]
query_count = 0
for source_path in source_files:
    source = source_path.read_text(encoding='utf-8')
    for sql in re.findall(r'r#"(.*?)"#', source, re.S):
        max_index = max((int(value) for value in re.findall(r'\?(\d+)', sql)), default=0)
        c.execute('EXPLAIN ' + sql, [None] * max_index)
        query_count += 1
print(f'PASS SQLite EXPLAIN: {query_count} compile-time SQL literals')
