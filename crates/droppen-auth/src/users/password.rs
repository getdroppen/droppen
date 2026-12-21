//! Argon2id cost parameters, password hashing and verification, and the user
//! name and password validation rules.
//!
//! Stateless policy only: nothing here touches SQLite or `users.json`.

use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};

use super::account::UserError;

/// Memory cost, in KiB. 64 MiB — the OWASP baseline for argon2id at `t=3`.
pub const MEMORY_KIB: u32 = 65536;
/// Time cost (passes).
pub const TIME_COST: u32 = 3;
/// Lanes. One: the verify already runs on a blocking thread and is serialized
/// against every other verify, so extra lanes buy latency at the cost of cores
/// this server would rather spend on the CLIs it drives.
pub const PARALLELISM: u32 = 1;

/// Shortest accepted password, in **code points** rather than bytes, so a
/// passphrase in a non-Latin script is not held to a stricter rule than the same
/// number of ASCII characters would be.
pub const MIN_PASSWORD_CHARS: usize = 12;
/// Longest accepted password, in bytes. argon2 has no practical input limit; this
/// is only here so an accidental paste of a file cannot become a hashing job.
pub const MAX_PASSWORD_BYTES: usize = 256;
/// Longest accepted user name.
pub const MAX_USERNAME: usize = 32;

/// Passwords that pass the length rule and are still the first thing anyone
/// guesses. Not a dictionary — a dictionary belongs in a separate data file and
/// would still be a rounding error against a real cracking list. What this stops
/// is the specific failure of a twelve-character rule being satisfied by
/// `123456789012`, which is the shape a hurried person reaches for.
const WORST_PASSWORDS: &[&str] = &[
    "123456789012",
    "1234567890123",
    "123456789abc",
    "111111111111",
    "000000000000",
    "121212121212",
    "123123123123",
    "abcdefghijkl",
    "qwertyuiopas",
    "qwertyuiop12",
    "1qaz2wsx3edc",
    "qazwsxedcrfv",
    "zaq12wsxcde3",
    "password1234",
    "passwordpassword",
    "administrator",
    "adminadmin12",
    "letmein12345",
    "iloveyou1234",
    "welcome12345",
    "changeme1234",
    "monkey123456",
    "dragon123456",
    "sunshine1234",
    "football1234",
    "trustno112345",
    "remotehand123",
];

/// A pre-computed argon2id hash of a value nobody knows, at this build's cost
/// parameters.
///
/// Verified against when the named user does not exist or is locked out, so that
/// all three refusals — no such user, wrong password, locked — cost one argon2
/// verification and take the same wall-clock time. A `OnceLock` that hashed
/// something on first use would make the *first* refusal of a process visibly
/// cheaper than the rest, which is the leak this exists to close, so the string
/// is a constant. `the_fake_hash_is_a_usable_phc_string_at_current_cost` pins
/// that it still parses and still matches the parameters above.
pub(super) const FAKE_PHC: &str = "$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHRzYWx0c2FsdA$P4RJDPnCPDrQCJDPZLYYBI6WVOsBSTiUAJgYqe4rTGw";

/// This build's argon2id, at the parameters named at the top of the module.
fn argon2() -> Result<Argon2<'static>, UserError> {
    let params = Params::new(MEMORY_KIB, TIME_COST, PARALLELISM, None).map_err(|error| UserError::Io(error.to_string()))?;
    Ok(Argon2::new(Algorithm::Argon2id, Version::V0x13, params))
}

/// Hash a password into a PHC string, salt and all.
pub fn hash_password(password: &str) -> Result<String, UserError> {
    let salt = SaltString::generate(&mut OsRng);
    let hash = argon2()?
        .hash_password(password.as_bytes(), &salt)
        .map_err(|error| UserError::Io(error.to_string()))?;
    Ok(hash.to_string())
}

/// Verify against a PHC string. The cost parameters come from the *hash*, which
/// is what lets an older, cheaper hash still be checked before it is replaced.
pub(super) fn verify_sync(phc: &str, password: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(phc) else {
        return false;
    };
    Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok()
}

/// Whether a stored hash is cheaper than what this build would produce.
///
/// Only ever upgrades. A hash made by a *newer*, more expensive build is left
/// alone: rolling a deployment back should not quietly weaken the file it shares
/// with the build it was rolled back from.
pub(super) fn needs_rehash(phc: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(phc) else {
        return true;
    };
    if parsed.algorithm.as_str() != Algorithm::Argon2id.ident().as_str() {
        return true;
    }
    let Ok(params) = Params::try_from(&parsed) else {
        return true;
    };
    params.m_cost() < MEMORY_KIB || params.t_cost() < TIME_COST || params.p_cost() < PARALLELISM
}

/// Whether `name` is a legal user name: `[a-z0-9._-]{1,32}`.
///
/// Refused rather than sanitised, in the spirit of
/// [`droppen_instance::instance::valid_name`]: a name that is silently lower-cased is a name
/// the person who typed it cannot find again, and one that is silently stripped
/// is two accounts that collapse into one.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_USERNAME
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'_' || b == b'-')
}

pub(super) fn check_name(name: &str) -> Result<String, UserError> {
    if valid_name(name) {
        Ok(name.to_string())
    } else {
        Err(UserError::Invalid(format!(
            "a user name is 1-{MAX_USERNAME} characters of a-z, 0-9, '.', '_' or '-': {name:?}"
        )))
    }
}

/// The password rules, all of them.
///
/// No character-class rule on purpose: "one upper, one digit, one symbol" pushes
/// people towards `Password1!`, which is shorter *and* more guessable than the
/// twelve characters this asks for instead. Length plus a list of the answers
/// everyone gives is the whole policy.
pub fn check_password(name: &str, password: &str) -> Result<(), UserError> {
    if password.chars().count() < MIN_PASSWORD_CHARS {
        return Err(UserError::Invalid(format!("a password is at least {MIN_PASSWORD_CHARS} characters long")));
    }
    if password.len() > MAX_PASSWORD_BYTES {
        return Err(UserError::Invalid(format!("a password is at most {MAX_PASSWORD_BYTES} bytes long")));
    }
    // Trimmed rather than rejected is how a password becomes un-typeable
    // somewhere else: the terminal that ate the space and the browser that kept
    // it would then disagree about what the password is.
    if password.trim() != password {
        return Err(UserError::Invalid("a password may not start or end with whitespace".into()));
    }
    if password.eq_ignore_ascii_case(name) {
        return Err(UserError::Invalid("a password may not be the user name".into()));
    }
    let lowered = password.to_lowercase();
    if WORST_PASSWORDS.contains(&lowered.as_str()) {
        return Err(UserError::Invalid("that password is one of the most common ones; pick another".into()));
    }
    Ok(())
}
