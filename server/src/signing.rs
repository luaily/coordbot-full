//! Signed actions. Every PC has an Ed25519 key per project (coordbot/signing.py) and signs each
//! request with it. The first signed request of a PC in a project fixes its key there. From then on
//! a copied PC token alone can't act: every request needs a fresh signature by that key.

use aws_lc_rs::signature::{UnparsedPublicKey, ED25519};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::store::{hex, Result, Store};

const VERSION: &str = "coordbot-1";
const PREFIX: &str = "ed25519:";
/// A PC's clock may be wrong. Older signatures are refused, and newer ones are remembered.
const MAX_SKEW_S: i64 = 24 * 3600;
const FIELDS: [&str; 17] = [
    "type", "agent", "session", "change", "id", "ts", "text", "ttl", "commit", "kind", "action",
    "branch", "to", "ref", "decision", "all", "every",
];

#[derive(Deserialize)]
pub struct Signature {
    key: String,
    sig: String,
    /// Makes two equal requests differ.
    id: String,
    ts: i64,
}

/// The exact bytes that are signed: every field with its length in front, so none can run into the
/// next. shared/signing_cases.json keeps this the same as in the client.
fn message(scope: &str, fields: &Map<String, Value>) -> Vec<u8> {
    let mut out = Vec::new();
    let mut add = |part: &str| {
        out.extend_from_slice(format!("{}:", part.len()).as_bytes());
        out.extend_from_slice(part.as_bytes());
        out.push(b',');
    };
    add(VERSION);
    add(scope);
    for name in FIELDS {
        match fields.get(name) {
            None | Some(Value::Null | Value::Bool(false)) => add(""),
            Some(Value::Bool(true)) => add("1"),
            Some(Value::String(s)) => add(s),
            Some(other) => add(&other.to_string()),
        }
    }
    for file in fields
        .get("files")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        add(file.as_str().unwrap_or_default());
    }
    out
}

fn raw_key(key: &str) -> Option<Vec<u8>> {
    let raw = URL_SAFE_NO_PAD.decode(key.strip_prefix(PREFIX)?).ok()?;
    (raw.len() == 32).then_some(raw)
}

fn verify(key: &str, sig: &str, message: &[u8]) -> bool {
    let (Some(key), Ok(sig)) = (raw_key(key), URL_SAFE_NO_PAD.decode(sig)) else {
        return false;
    };
    UnparsedPublicKey::new(&ED25519, key)
        .verify(message, &sig)
        .is_ok()
}

/// Short name of a key, for people.
fn fingerprint(key: &str) -> String {
    hex(&Sha256::digest(raw_key(key).unwrap_or_default())[..4])
}

/// Work gets an id like cb-7k2m9qx.
pub fn valid_change(id: &str) -> bool {
    id.strip_prefix("cb-").is_some_and(|rest| {
        (4..=12).contains(&rest.len())
            && rest
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    })
}

impl Store {
    /// The key's short name, or None for a PC that has never signed here. The inner error says why
    /// the request is refused. `fields` is what the request asks for.
    pub fn check_signature(
        &self,
        project: i64,
        pc: i64,
        signature: Option<&Signature>,
        mut fields: Map<String, Value>,
        now: i64,
    ) -> Result<std::result::Result<Option<String>, &'static str>> {
        let known: Option<String> = self
            .conn
            .query_row(
                "SELECT key FROM signing_keys WHERE pc_id = ?1 AND project_id = ?2",
                params![pc, project],
                |r| r.get(0),
            )
            .optional()?;
        let Some(s) = signature else {
            return Ok(match known {
                None => Ok(None),
                Some(_) => Err("this PC signs its actions, and this one isn't signed: update coordbot (`coordbot update`) and restart your agent"),
            });
        };
        if known.as_ref().is_some_and(|k| *k != s.key) {
            return Ok(Err("this PC used another signing key before. If you lost or replaced it, run `coordbot connect` again"));
        }
        if (now - s.ts).abs() > MAX_SKEW_S {
            return Ok(Err(
                "the signature is too old or from the future: check this PC's clock",
            ));
        }
        fields.insert("id".into(), Value::from(s.id.as_str()));
        fields.insert("ts".into(), Value::from(s.ts));
        let message = message(&format!("project:{project}"), &fields);
        if !verify(&s.key, &s.sig, &message) {
            return Ok(Err("the signature doesn't match this action"));
        }
        self.conn.execute(
            "DELETE FROM used_signatures WHERE used_at < ?1",
            params![now - 2 * MAX_SKEW_S],
        )?;
        // the hash of the message, not of the signature: one message can have several valid ones
        let used = &Sha256::digest(&message)[..16];
        let new = self.conn.execute(
            "INSERT OR IGNORE INTO used_signatures (hash, used_at) VALUES (?1, ?2)",
            params![used, now],
        )?;
        if new == 0 {
            return Ok(Err("this signature was used before"));
        }
        if known.is_none() {
            self.conn.execute(
                "INSERT INTO signing_keys (pc_id, project_id, key, added_at) VALUES (?1, ?2, ?3, ?4)",
                params![pc, project, s.key, now],
            )?;
        }
        Ok(Ok(Some(fingerprint(&s.key))))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
    use serde_json::json;

    use super::*;
    use crate::store::{object, Limits};

    #[test]
    fn same_as_the_client() {
        let cases: Vec<Value> =
            serde_json::from_str(include_str!("../../shared/signing_cases.json")).unwrap();
        assert!(!cases.is_empty());
        for c in cases {
            let text = |k: &str| c[k].as_str().unwrap();
            let message = message(text("scope"), c["fields"].as_object().unwrap());
            assert_eq!(String::from_utf8(message.clone()).unwrap(), text("message"));
            assert!(verify(text("key"), text("sig"), &message));
            assert!(!verify(text("key"), text("sig"), &message[1..]));
            assert!(!verify("ed25519:AAAA", text("sig"), &message));
        }
    }

    /// Signs like a PC does.
    fn sign(
        keys: &Ed25519KeyPair,
        scope: &str,
        id: &str,
        ts: i64,
    ) -> (Signature, Map<String, Value>) {
        let mut fields = object(json!({"type": "release", "agent": "a", "all": true}));
        let asked = fields.clone();
        fields.insert("id".into(), json!(id));
        fields.insert("ts".into(), json!(ts));
        let signature = Signature {
            key: format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(keys.public_key())),
            sig: URL_SAFE_NO_PAD.encode(keys.sign(&message(scope, &fields))),
            id: id.into(),
            ts,
        };
        (signature, asked)
    }

    #[test]
    fn only_fresh_signatures_by_the_first_key_count() {
        const NOW: i64 = 1_000_000;
        let s = Store::open(Path::new(":memory:"), Limits::default()).unwrap();
        let user = s.add_user("alice", NOW).unwrap();
        let (one, two) = (
            s.add_project("one", NOW).unwrap(),
            s.add_project("two", NOW).unwrap(),
        );
        let pc = s.add_pc(user, "laptop", "t", NOW).unwrap();
        let keys = |n: u8| Ed25519KeyPair::from_seed_unchecked(&[n; 32]).unwrap();
        let (mine, other) = (keys(1), keys(2));
        let scope = format!("project:{one}");
        let try_it = |project, signed: Option<&(Signature, Map<String, Value>)>, now| {
            let (signature, asked) =
                signed.map_or((None, Map::new()), |s| (Some(&s.0), s.1.clone()));
            s.check_signature(project, pc, signature, asked, now)
                .unwrap()
        };

        assert_eq!(try_it(one, None, NOW), Ok(None), "an older client");
        let mut changed = sign(&mine, &scope, "0", NOW);
        changed.1.insert("agent".into(), json!("b"));
        assert!(try_it(one, Some(&changed), NOW).is_err());
        assert_eq!(
            try_it(one, None, NOW),
            Ok(None),
            "a bad signature fixes no key"
        );

        let first = sign(&mine, &scope, "1", NOW);
        let name = try_it(one, Some(&first), NOW).unwrap().unwrap();
        assert_eq!(name.len(), 8);
        assert!(try_it(one, Some(&first), NOW).is_err(), "used twice");
        assert!(try_it(one, None, NOW).is_err(), "not signed any more");
        assert!(try_it(one, Some(&sign(&other, &scope, "2", NOW)), NOW).is_err());
        assert!(try_it(
            one,
            Some(&sign(&mine, &scope, "3", NOW - MAX_SKEW_S - 1)),
            NOW
        )
        .is_err());
        assert!(
            try_it(two, Some(&sign(&mine, &scope, "4", NOW)), NOW).is_err(),
            "other project"
        );

        // a signature is remembered for as long as its time is accepted
        let ahead = sign(&mine, &scope, "5", NOW + MAX_SKEW_S);
        assert!(try_it(one, Some(&ahead), NOW).is_ok());
        assert!(try_it(one, Some(&ahead), NOW + 2 * MAX_SKEW_S).is_err());
        assert_eq!(try_it(two, None, NOW), Ok(None), "keys are per project");
    }

    #[test]
    fn change_ids() {
        assert!(valid_change("cb-7k2m9qx"));
        for bad in [
            "",
            "cb-",
            "cb-abc",
            "cb-ABCDEFG",
            "7k2m9qx",
            "cb-<b>hi</b>",
            "cb-aaaaaaaaaaaaa",
        ] {
            assert!(!valid_change(bad), "{bad}");
        }
    }
}
