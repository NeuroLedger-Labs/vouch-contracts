#![no_std]
//! Vouch escrow: milestone payments held by the contract, released by the client, auto-released after a
//! review window, or settled by an arbiter / a 30-day timeout if disputed. Ratings build on-chain reputation.
//!
//! Mirrors `vouch-api`'s `machine.js` rule for rule, so the API can predict exactly what this contract allows.

use soroban_sdk::{contract, contracterror, contractimpl, contracttype, symbol_short, token, Address, Env, Vec};

const MAX_MILESTONES: u32 = 20;
const MAX_AMOUNT: i128 = 1_000_000_000_000_000_000; // 10^18
const MIN_REVIEW: u64 = 3_600;
const MAX_REVIEW: u64 = 30 * 86_400;
const DISPUTE_TIMEOUT: u64 = 30 * 86_400;
const MAX_FEE_BPS: u32 = 1_000;
const DAY_LEDGERS: u32 = 17_280;
const TTL_THRESHOLD: u32 = 30 * DAY_LEDGERS;
const TTL_EXTEND_TO: u32 = 120 * DAY_LEDGERS;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum Error {
    NotFound = 1,
    InvalidParty = 2,
    InvalidAmount = 3,
    InvalidMilestones = 4,
    InvalidReviewWindow = 5,
    InvalidStatus = 6,
    InvalidMilestone = 7,
    InvalidMilestoneStatus = 8,
    NotSubmitted = 9,
    ReviewWindowActive = 10,
    WorkStarted = 11,
    InvalidSplit = 12,
    NotExpired = 13,
    InvalidScore = 14,
    AlreadyRated = 15,
    Unauthorized = 16,
    InvalidFee = 17,
}

#[contracttype]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Status { Active, Completed, Disputed, Resolved, Cancelled }

#[contracttype]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum MStatus { Pending, Submitted, Released }

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Milestone { pub amount: i128, pub status: MStatus, pub submitted_at: u64 }

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Escrow {
    pub client: Address,
    pub freelancer: Address,
    pub token: Address,
    pub status: Status,
    pub total: i128,
    pub released: i128,
    pub milestones: Vec<Milestone>,
    pub review_secs: u64,
    pub fee_bps: u32,
    pub disputed_at: u64,
    pub rated_by_client: u32,     // 0 = not yet, else 1..=5
    pub rated_by_freelancer: u32,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq, Default)]
pub struct Reputation { pub ratings: u32, pub sum: u32, pub completed: u32, pub disputed: u32 }

#[contracttype]
enum Key { Admin, Treasury, FeeBps, Next, Escrow(u64), Rep(Address) }

#[contract]
pub struct Vouch;

#[contractimpl]
impl Vouch {
    /// `admin` is the arbiter. `treasury` receives the platform fee (`fee_bps` of each payout to the freelancer).
    pub fn __constructor(env: Env, admin: Address, treasury: Address, fee_bps: u32) {
        if fee_bps > MAX_FEE_BPS {
            panic!("fee too high");
        }
        let s = env.storage().instance();
        s.set(&Key::Admin, &admin);
        s.set(&Key::Treasury, &treasury);
        s.set(&Key::FeeBps, &fee_bps);
        s.set(&Key::Next, &1u64);
    }

    /// Create and fully fund an escrow in one transaction (the client signs once).
    pub fn create(env: Env, client: Address, freelancer: Address, token_addr: Address, amounts: Vec<i128>, review_secs: u64) -> Result<u64, Error> {
        client.require_auth();
        if client == freelancer || freelancer == env.current_contract_address() || client == env.current_contract_address() || token_addr == env.current_contract_address() {
            return Err(Error::InvalidParty);
        }
        if amounts.is_empty() || amounts.len() > MAX_MILESTONES {
            return Err(Error::InvalidMilestones);
        }
        if !(MIN_REVIEW..=MAX_REVIEW).contains(&review_secs) {
            return Err(Error::InvalidReviewWindow);
        }
        let mut total: i128 = 0;
        let mut milestones = Vec::new(&env);
        for a in amounts.iter() {
            if a <= 0 || a > MAX_AMOUNT {
                return Err(Error::InvalidAmount);
            }
            total += a;
            milestones.push_back(Milestone { amount: a, status: MStatus::Pending, submitted_at: 0 });
        }
        if total > MAX_AMOUNT {
            return Err(Error::InvalidAmount);
        }
        token::Client::new(&env, &token_addr).transfer(&client, &env.current_contract_address(), &total);

        let id: u64 = env.storage().instance().get(&Key::Next).unwrap_or(1);
        env.storage().instance().set(&Key::Next, &(id + 1));
        let fee_bps: u32 = env.storage().instance().get(&Key::FeeBps).unwrap_or(0);
        let e = Escrow {
            client: client.clone(), freelancer: freelancer.clone(), token: token_addr, status: Status::Active, total, released: 0,
            milestones, review_secs, fee_bps, disputed_at: 0, rated_by_client: 0, rated_by_freelancer: 0,
        };
        Self::save(&env, id, &e);
        env.events().publish((symbol_short!("created"), id), (client, freelancer, total));
        Ok(id)
    }

    pub fn submit(env: Env, id: u64, index: u32) -> Result<(), Error> {
        let mut e = Self::load(&env, id)?;
        e.freelancer.require_auth();
        Self::require_active(&e)?;
        let mut m = e.milestones.get(index).ok_or(Error::InvalidMilestone)?;
        if m.status != MStatus::Pending {
            return Err(Error::InvalidMilestoneStatus);
        }
        m.status = MStatus::Submitted;
        m.submitted_at = env.ledger().timestamp();
        e.milestones.set(index, m);
        Self::save(&env, id, &e);
        env.events().publish((symbol_short!("submit"), id), index);
        Ok(())
    }

    /// Client pays a milestone (submitted or not).
    pub fn approve(env: Env, id: u64, index: u32) -> Result<(), Error> {
        let mut e = Self::load(&env, id)?;
        e.client.require_auth();
        Self::require_active(&e)?;
        let m = e.milestones.get(index).ok_or(Error::InvalidMilestone)?;
        if m.status == MStatus::Released {
            return Err(Error::InvalidMilestoneStatus);
        }
        Self::release(&env, id, &mut e, index, m);
        Ok(())
    }

    /// Freelancer collects a submitted milestone once the client has been silent for the whole review window.
    pub fn claim(env: Env, id: u64, index: u32) -> Result<(), Error> {
        let mut e = Self::load(&env, id)?;
        e.freelancer.require_auth();
        Self::require_active(&e)?;
        let m = e.milestones.get(index).ok_or(Error::InvalidMilestone)?;
        if m.status != MStatus::Submitted {
            return Err(Error::NotSubmitted);
        }
        if env.ledger().timestamp() < m.submitted_at + e.review_secs {
            return Err(Error::ReviewWindowActive);
        }
        Self::release(&env, id, &mut e, index, m);
        Ok(())
    }

    pub fn dispute(env: Env, id: u64, caller: Address) -> Result<(), Error> {
        let mut e = Self::load(&env, id)?;
        caller.require_auth();
        if caller != e.client && caller != e.freelancer {
            return Err(Error::Unauthorized);
        }
        Self::require_active(&e)?;
        e.status = Status::Disputed;
        e.disputed_at = env.ledger().timestamp();
        Self::bump_rep(&env, &e.client, |r| r.disputed += 1);
        Self::bump_rep(&env, &e.freelancer, |r| r.disputed += 1);
        Self::save(&env, id, &e);
        env.events().publish((symbol_short!("dispute"), id), caller);
        Ok(())
    }

    /// Arbiter (admin) splits what is still held: `freelancer_bps`/10000 to the freelancer (less fee), the rest refunded.
    pub fn resolve(env: Env, id: u64, freelancer_bps: u32) -> Result<(), Error> {
        let admin: Address = env.storage().instance().get(&Key::Admin).expect("not initialised");
        admin.require_auth();
        if freelancer_bps > 10_000 {
            return Err(Error::InvalidSplit);
        }
        let mut e = Self::load(&env, id)?;
        if e.status != Status::Disputed {
            return Err(Error::InvalidStatus);
        }
        Self::settle(&env, id, &mut e, freelancer_bps);
        Ok(())
    }

    /// Anyone can settle a dispute 50/50 once 30 days have passed, so funds can never be stuck.
    pub fn resolve_timeout(env: Env, id: u64) -> Result<(), Error> {
        let mut e = Self::load(&env, id)?;
        if e.status != Status::Disputed {
            return Err(Error::InvalidStatus);
        }
        if env.ledger().timestamp() < e.disputed_at + DISPUTE_TIMEOUT {
            return Err(Error::NotExpired);
        }
        Self::settle(&env, id, &mut e, 5_000);
        Ok(())
    }

    /// Full refund, only while no milestone has been submitted or paid.
    pub fn cancel(env: Env, id: u64) -> Result<(), Error> {
        let mut e = Self::load(&env, id)?;
        e.client.require_auth();
        Self::require_active(&e)?;
        if e.milestones.iter().any(|m| m.status != MStatus::Pending) {
            return Err(Error::WorkStarted);
        }
        token::Client::new(&env, &e.token).transfer(&env.current_contract_address(), &e.client, &e.total);
        e.status = Status::Cancelled;
        e.released = e.total;
        Self::save(&env, id, &e);
        env.events().publish((symbol_short!("cancel"), id), e.total);
        Ok(())
    }

    /// Each party rates the other once, after the escrow finished (completed or resolved).
    pub fn rate(env: Env, id: u64, rater: Address, score: u32) -> Result<(), Error> {
        let mut e = Self::load(&env, id)?;
        rater.require_auth();
        if e.status != Status::Completed && e.status != Status::Resolved {
            return Err(Error::InvalidStatus);
        }
        if !(1..=5).contains(&score) {
            return Err(Error::InvalidScore);
        }
        let target = if rater == e.client {
            if e.rated_by_client != 0 { return Err(Error::AlreadyRated); }
            e.rated_by_client = score;
            e.freelancer.clone()
        } else if rater == e.freelancer {
            if e.rated_by_freelancer != 0 { return Err(Error::AlreadyRated); }
            e.rated_by_freelancer = score;
            e.client.clone()
        } else {
            return Err(Error::Unauthorized);
        };
        Self::bump_rep(&env, &target, |r| { r.ratings += 1; r.sum += score; });
        Self::save(&env, id, &e);
        env.events().publish((symbol_short!("rate"), id), (rater, score));
        Ok(())
    }

    pub fn get(env: Env, id: u64) -> Result<Escrow, Error> { Self::load(&env, id) }

    pub fn reputation(env: Env, who: Address) -> Reputation {
        env.storage().persistent().get(&Key::Rep(who)).unwrap_or_default()
    }

    // ---- internals ----------------------------------------------------------------------------

    fn load(env: &Env, id: u64) -> Result<Escrow, Error> {
        let k = Key::Escrow(id);
        let e = env.storage().persistent().get(&k).ok_or(Error::NotFound)?;
        env.storage().persistent().extend_ttl(&k, TTL_THRESHOLD, TTL_EXTEND_TO);
        Ok(e)
    }

    fn save(env: &Env, id: u64, e: &Escrow) {
        let k = Key::Escrow(id);
        env.storage().persistent().set(&k, e);
        env.storage().persistent().extend_ttl(&k, TTL_THRESHOLD, TTL_EXTEND_TO);
    }

    fn require_active(e: &Escrow) -> Result<(), Error> {
        if e.status == Status::Active { Ok(()) } else { Err(Error::InvalidStatus) }
    }

    fn bump_rep(env: &Env, who: &Address, f: impl FnOnce(&mut Reputation)) {
        let k = Key::Rep(who.clone());
        let mut r: Reputation = env.storage().persistent().get(&k).unwrap_or_default();
        f(&mut r);
        env.storage().persistent().set(&k, &r);
        env.storage().persistent().extend_ttl(&k, TTL_THRESHOLD, TTL_EXTEND_TO);
    }

    /// Pay `gross` toward the freelancer: fee to the treasury, the rest to the freelancer.
    fn pay_freelancer(env: &Env, e: &Escrow, gross: i128) {
        if gross <= 0 { return; }
        let fee = gross * (e.fee_bps as i128) / 10_000;
        let t = token::Client::new(env, &e.token);
        if fee > 0 {
            let treasury: Address = env.storage().instance().get(&Key::Treasury).expect("not initialised");
            t.transfer(&env.current_contract_address(), &treasury, &fee);
        }
        t.transfer(&env.current_contract_address(), &e.freelancer, &(gross - fee));
    }

    fn release(env: &Env, id: u64, e: &mut Escrow, index: u32, mut m: Milestone) {
        m.status = MStatus::Released;
        let amount = m.amount;
        e.milestones.set(index, m);
        e.released += amount;
        Self::pay_freelancer(env, e, amount);
        if e.milestones.iter().all(|x| x.status == MStatus::Released) {
            e.status = Status::Completed;
            Self::bump_rep(env, &e.client, |r| r.completed += 1);
            Self::bump_rep(env, &e.freelancer, |r| r.completed += 1);
        }
        Self::save(env, id, e);
        env.events().publish((symbol_short!("release"), id), (index, amount));
    }

    fn settle(env: &Env, id: u64, e: &mut Escrow, freelancer_bps: u32) {
        let remaining = e.total - e.released;
        let to_freelancer = remaining * (freelancer_bps as i128) / 10_000;
        let to_client = remaining - to_freelancer;
        Self::pay_freelancer(env, e, to_freelancer);
        if to_client > 0 {
            token::Client::new(env, &e.token).transfer(&env.current_contract_address(), &e.client, &to_client);
        }
        e.released = e.total;
        e.status = Status::Resolved;
        Self::save(env, id, e);
        env.events().publish((symbol_short!("resolved"), id), (freelancer_bps, to_freelancer, to_client));
    }
}

#[cfg(test)]
mod test;
