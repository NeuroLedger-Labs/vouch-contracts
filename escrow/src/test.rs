#![cfg(test)]
extern crate std;

use super::*;
use soroban_sdk::testutils::{Address as _, Ledger};
use soroban_sdk::token::{Client as TokenClient, StellarAssetClient};
use soroban_sdk::{vec, Address, Env};

struct Ctx<'a> {
    env: Env,
    v: VouchClient<'a>,
    token: TokenClient<'a>,
    admin: Address,
    treasury: Address,
    client: Address,
    freelancer: Address,
}

fn setup<'a>(fee_bps: u32) -> Ctx<'a> {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_000_000);
    let (admin, treasury, client, freelancer) = (Address::generate(&env), Address::generate(&env), Address::generate(&env), Address::generate(&env));
    let sac = env.register_stellar_asset_contract_v2(Address::generate(&env));
    StellarAssetClient::new(&env, &sac.address()).mint(&client, &1_000_000);
    let id = env.register(Vouch, (&admin, &treasury, fee_bps));
    Ctx { v: VouchClient::new(&env, &id), token: TokenClient::new(&env, &sac.address()), env, admin, treasury, client, freelancer }
}

fn make(c: &Ctx) -> u64 {
    c.v.create(&c.client, &c.freelancer, &c.token.address, &vec![&c.env, 1_000i128, 3_000i128], &3_600u64)
}

#[test]
fn create_locks_funds_in_the_contract() {
    let c = setup(0);
    let id = make(&c);
    assert_eq!(id, 1);
    assert_eq!(c.token.balance(&c.client), 996_000);
    assert_eq!(c.token.balance(&c.v.address), 4_000);
    assert_eq!(c.v.get(&id).total, 4_000);
}

#[test]
fn create_validation() {
    let c = setup(0);
    let t = &c.token.address;
    let ok = vec![&c.env, 10i128];
    assert_eq!(c.v.try_create(&c.client, &c.client, t, &ok, &3_600u64), Err(Ok(Error::InvalidParty)));
    assert_eq!(c.v.try_create(&c.client, &c.freelancer, t, &vec![&c.env], &3_600u64), Err(Ok(Error::InvalidMilestones)));
    assert_eq!(c.v.try_create(&c.client, &c.freelancer, t, &vec![&c.env, 0i128], &3_600u64), Err(Ok(Error::InvalidAmount)));
    assert_eq!(c.v.try_create(&c.client, &c.freelancer, t, &vec![&c.env, -5i128], &3_600u64), Err(Ok(Error::InvalidAmount)));
    assert_eq!(c.v.try_create(&c.client, &c.freelancer, t, &ok, &10u64), Err(Ok(Error::InvalidReviewWindow)));
    assert_eq!(c.v.try_create(&c.client, &c.freelancer, &c.v.address, &ok, &3_600u64), Err(Ok(Error::InvalidParty)));
}

#[test]
fn happy_path_with_fee_and_reputation() {
    let c = setup(250); // 2.5%
    let id = make(&c);
    c.v.submit(&id, &0);
    c.v.approve(&id, &0);
    assert_eq!(c.token.balance(&c.freelancer), 975);
    assert_eq!(c.token.balance(&c.treasury), 25);
    c.v.approve(&id, &1); // client may pay without a submission
    assert_eq!(c.v.get(&id).status, Status::Completed);
    assert_eq!(c.token.balance(&c.v.address), 0);
    assert_eq!(c.token.balance(&c.freelancer) + c.token.balance(&c.treasury), 4_000);

    c.v.rate(&id, &c.client, &5);
    c.v.rate(&id, &c.freelancer, &3);
    assert_eq!(c.v.try_rate(&id, &c.client, &4), Err(Ok(Error::AlreadyRated)));
    let r = c.v.reputation(&c.freelancer);
    assert_eq!((r.ratings, r.sum, r.completed), (1, 5, 1));
    assert_eq!(c.v.reputation(&c.client).sum, 3);
}

#[test]
fn claim_only_after_review_window() {
    let c = setup(0);
    let id = make(&c);
    assert_eq!(c.v.try_claim(&id, &0), Err(Ok(Error::NotSubmitted)));
    c.v.submit(&id, &0);
    c.env.ledger().set_timestamp(1_000_000 + 3_599);
    assert_eq!(c.v.try_claim(&id, &0), Err(Ok(Error::ReviewWindowActive)));
    c.env.ledger().set_timestamp(1_000_000 + 3_600);
    c.v.claim(&id, &0);
    assert_eq!(c.token.balance(&c.freelancer), 1_000);
}

#[test]
fn double_actions_rejected() {
    let c = setup(0);
    let id = make(&c);
    c.v.submit(&id, &0);
    assert_eq!(c.v.try_submit(&id, &0), Err(Ok(Error::InvalidMilestoneStatus)));
    c.v.approve(&id, &0);
    assert_eq!(c.v.try_approve(&id, &0), Err(Ok(Error::InvalidMilestoneStatus)));
    assert_eq!(c.v.try_approve(&id, &9), Err(Ok(Error::InvalidMilestone)));
}

#[test]
fn dispute_freezes_and_arbiter_split_conserves_tokens() {
    let c = setup(100);
    let id = make(&c);
    c.v.approve(&id, &0); // 1000 paid, 3000 held
    c.v.dispute(&id, &c.freelancer);
    assert_eq!(c.v.try_approve(&id, &1), Err(Ok(Error::InvalidStatus)));
    assert_eq!(c.v.try_cancel(&id), Err(Ok(Error::InvalidStatus)));
    assert_eq!(c.v.try_resolve(&id, &10_001), Err(Ok(Error::InvalidSplit)));
    c.v.resolve(&id, &3_333);
    assert_eq!(c.v.get(&id).status, Status::Resolved);
    assert_eq!(c.token.balance(&c.v.address), 0);
    let total = c.token.balance(&c.client) + c.token.balance(&c.freelancer) + c.token.balance(&c.treasury);
    assert_eq!(total, 1_000_000, "no tokens created or destroyed");
    assert_eq!(c.v.reputation(&c.client).disputed, 1);
}

#[test]
fn only_parties_can_dispute() {
    let c = setup(0);
    let id = make(&c);
    assert_eq!(c.v.try_dispute(&id, &Address::generate(&c.env)), Err(Ok(Error::Unauthorized)));
}

#[test]
fn timeout_settles_fifty_fifty_for_anyone() {
    let c = setup(0);
    let id = make(&c);
    c.v.dispute(&id, &c.client);
    c.env.ledger().set_timestamp(1_000_000 + 30 * 86_400 - 1);
    assert_eq!(c.v.try_resolve_timeout(&id), Err(Ok(Error::NotExpired)));
    c.env.ledger().set_timestamp(1_000_000 + 30 * 86_400);
    c.v.resolve_timeout(&id);
    assert_eq!(c.token.balance(&c.freelancer), 2_000);
    assert_eq!(c.token.balance(&c.client), 998_000);
}

#[test]
fn cancel_refunds_only_before_any_work() {
    let c = setup(0);
    let id = make(&c);
    c.v.cancel(&id);
    assert_eq!(c.token.balance(&c.client), 1_000_000);
    assert_eq!(c.v.get(&id).status, Status::Cancelled);

    let id2 = make(&c);
    c.v.submit(&id2, &0);
    assert_eq!(c.v.try_cancel(&id2), Err(Ok(Error::WorkStarted)));
}

#[test]
fn rating_requires_finished_escrow_valid_score_and_a_party() {
    let c = setup(0);
    let id = make(&c);
    assert_eq!(c.v.try_rate(&id, &c.client, &5), Err(Ok(Error::InvalidStatus)));
    c.v.approve(&id, &0);
    c.v.approve(&id, &1);
    assert_eq!(c.v.try_rate(&id, &c.client, &0), Err(Ok(Error::InvalidScore)));
    assert_eq!(c.v.try_rate(&id, &c.client, &6), Err(Ok(Error::InvalidScore)));
    assert_eq!(c.v.try_rate(&id, &Address::generate(&c.env), &5), Err(Ok(Error::Unauthorized)));
}

#[test]
fn unknown_escrow() {
    let c = setup(0);
    assert_eq!(c.v.try_get(&99), Err(Ok(Error::NotFound)));
    assert_eq!(c.v.try_submit(&99, &0), Err(Ok(Error::NotFound)));
}

#[test]
#[should_panic]
fn create_requires_client_auth() {
    let env = Env::default(); // no mock_all_auths
    let admin = Address::generate(&env);
    let id = env.register(Vouch, (&admin, &admin, 0u32));
    let v = VouchClient::new(&env, &id);
    v.create(&Address::generate(&env), &Address::generate(&env), &Address::generate(&env), &vec![&env, 10i128], &3_600u64);
}

#[test]
#[should_panic(expected = "fee too high")]
fn constructor_rejects_excessive_fee() {
    let env = Env::default();
    let a = Address::generate(&env);
    env.register(Vouch, (&a, &a, 5_000u32));
}

#[allow(dead_code)]
fn _unused(c: &Ctx) { let _ = &c.admin; }
