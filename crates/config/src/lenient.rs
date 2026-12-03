// SPDX-License-Identifier: GPL-3.0-or-later
//! Reading a config file that isn't quite right: what this server can't
//! use is set aside with a warning instead of stopping it.
//!
//! * A setting it doesn't know (a typo, a newer or older server's, an
//!   unrelated section) is left out: the JSON Schema says which keys each
//!   section has.
//! * A value it can't take (the wrong type, an unknown choice) is left
//!   out too, so its default holds: each section and setting is tried on
//!   its own (`default` makes a lone setting a complete config) and what
//!   fails is dropped, as small as it can be. A list entry (a skimmer, a
//!   propagation target) that fails is dropped whole: with one setting
//!   defaulted it would be another one.
//!
//! Still errors: a file that isn't TOML at all (nothing can be trusted
//! in it), and a value in `[auth]` that can't be read (a password hash
//! or token falling back to its default would open the server).

use crate::Config;
use serde_json::Value as Json;
use toml::{Table, Value};

/// Where a value sits: a key with the values of its table's required
/// keys (a test needs them), or a list entry (1-based in messages).
#[derive(Clone)]
enum Seg {
    Key(String, Table),
    Index(usize),
}

fn show(path: &[Seg]) -> String {
    let mut s = String::new();
    for p in path {
        match p {
            Seg::Key(k, _) => {
                if !s.is_empty() {
                    s.push('.');
                }
                s.push_str(k);
            }
            Seg::Index(i) => s.push_str(&format!("[{}]", i + 1)),
        }
    }
    s
}

/// `v` placed at `path` in an otherwise empty config, read.
fn test(path: &[Seg], v: &Value) -> Result<(), toml::de::Error> {
    let mut v = v.clone();
    for seg in path.iter().rev() {
        v = match seg {
            Seg::Key(k, required) => {
                let mut t = required.clone();
                t.insert(k.clone(), v);
                Value::Table(t)
            }
            Seg::Index(_) => Value::Array(vec![v]),
        };
    }
    v.try_into::<Config>().map(|_| ())
}

/// The schema node `s` stands for: `$ref`s followed, and of an
/// `anyOf`/`oneOf` (an `Option`) the first that isn't null.
fn resolve<'a>(s: &'a Json, defs: &'a Json) -> &'a Json {
    if let Some(d) = s
        .get("$ref")
        .and_then(Json::as_str)
        .and_then(|r| r.strip_prefix("#/$defs/"))
        .and_then(|n| defs.get(n))
    {
        return resolve(d, defs);
    }
    for k in ["anyOf", "oneOf"] {
        let alt = s
            .get(k)
            .and_then(Json::as_array)
            .and_then(|alts| {
                alts.iter()
                    .find(|a| a.get("type").and_then(Json::as_str) != Some("null"))
            })
            // an enum's alternatives are strings, nothing to go into
            .filter(|a| a.get("$ref").is_some() || a.get("properties").is_some());
        if let Some(a) = alt {
            return resolve(a, defs);
        }
    }
    s
}

/// The schema of `key` in the table of schema `s` (None: unknown).
fn field<'a>(s: &'a Json, key: &str) -> Option<&'a Json> {
    if let Some(p) = s.get("properties").and_then(|p| p.get(key)) {
        return Some(p);
    }
    match s.get("additionalProperties") {
        Some(Json::Bool(false)) => None,
        // a map's values
        Some(a @ Json::Object(_)) => Some(a),
        _ if s.get("properties").is_some() => None,
        _ => Some(&Json::Null),
    }
}

/// Drop the keys the schema doesn't have.
fn strip(v: &mut Value, s: &Json, defs: &Json, path: &str, warn: &mut Vec<String>) {
    let s = resolve(s, defs);
    match v {
        Value::Table(t) => {
            let keys: Vec<String> = t.keys().cloned().collect();
            for k in keys {
                let p = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                match field(s, &k) {
                    Some(fs) => strip(t.get_mut(&k).expect("listed"), fs, defs, &p, warn),
                    None => {
                        t.remove(&k);
                        warn.push(format!("unknown setting `{p}`: ignored"));
                    }
                }
            }
        }
        Value::Array(a) => {
            if let Some(items) = s.get("items") {
                for (i, x) in a.iter_mut().enumerate() {
                    strip(x, items, defs, &format!("{path}[{}]", i + 1), warn);
                }
            }
        }
        _ => {}
    }
}

/// `v` at `path`, with what can't be read taken out (None: nothing of it
/// can be). `s` is its schema.
fn fix(
    path: &[Seg],
    v: Value,
    s: &Json,
    defs: &Json,
    warn: &mut Vec<String>,
) -> Result<Option<Value>, toml::de::Error> {
    let err = match test(path, &v) {
        Ok(()) => return Ok(Some(v)),
        Err(e) => e,
    };
    let s = resolve(s, defs);
    let inner = match v {
        Value::Table(t) => {
            let required: Table = s
                .get("required")
                .and_then(Json::as_array)
                .into_iter()
                .flatten()
                .filter_map(Json::as_str)
                .filter_map(|k| t.get(k).map(|x| (k.to_string(), x.clone())))
                .collect();
            let mut out = Table::new();
            for (k, x) in t {
                let mut req = required.clone();
                req.remove(&k);
                let mut p = path.to_vec();
                p.push(Seg::Key(k.clone(), req));
                let fs = field(s, &k).unwrap_or(&Json::Null);
                if let Some(x) = fix(&p, x, fs, defs, warn)? {
                    out.insert(k, x);
                }
            }
            Value::Table(out)
        }
        Value::Array(a) => {
            // an entry (a skimmer, a target) goes whole: with a setting
            // defaulted it would be another one
            let mut out = Vec::new();
            for (i, x) in a.into_iter().enumerate() {
                let mut p = path.to_vec();
                p.push(Seg::Index(i));
                match test(&p, &x) {
                    Ok(()) => out.push(x),
                    Err(e) => dropped(&p, &e, "this entry is ignored", warn)?,
                }
            }
            Value::Array(out)
        }
        _ => {
            dropped(path, &err, "ignored (the default holds)", warn)?;
            return Ok(None);
        }
    };
    // what's left of a table or list may still not go together
    match test(path, &inner) {
        Ok(()) => Ok(Some(inner)),
        Err(e) => {
            dropped(path, &e, "ignored (the defaults hold)", warn)?;
            Ok(None)
        }
    }
}

/// Note that `path` is left out, or fail if it is in `[auth]`.
fn dropped(
    path: &[Seg],
    e: &toml::de::Error,
    what: &str,
    warn: &mut Vec<String>,
) -> Result<(), toml::de::Error> {
    let msg = format!("`{}`: {}", show(path), one_line(e));
    if matches!(path.first(), Some(Seg::Key(k, _)) if k == "auth") {
        return Err(<toml::de::Error as serde::de::Error>::custom(msg));
    }
    warn.push(format!("{msg}; {what}"));
    Ok(())
}

fn one_line(e: &toml::de::Error) -> String {
    e.message().split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Config {
    /// Read a config, setting aside with a warning each what it can't use
    /// (the module doc): the config and the warnings.
    pub fn parse_lenient(s: &str) -> Result<(Self, Vec<String>), toml::de::Error> {
        let table: Table = s.parse()?;
        let mut v = Value::Table(table);
        if let Ok(c) = v.clone().try_into::<Config>() {
            return Ok((c, Vec::new()));
        }
        let schema = serde_json::to_value(Self::schema()).expect("schema serialises");
        let defs = schema.get("$defs").cloned().unwrap_or(Json::Null);
        let mut warn = Vec::new();
        strip(&mut v, &schema, &defs, "", &mut warn);
        let Value::Table(t) = v else {
            unreachable!("a table stays one")
        };
        let mut out = Table::new();
        for (k, x) in t {
            let p = [Seg::Key(k.clone(), Table::new())];
            let fs = field(&schema, &k).unwrap_or(&Json::Null);
            if let Some(x) = fix(&p, x, fs, &defs, &mut warn)? {
                out.insert(k, x);
            }
        }
        let c = Value::Table(out).try_into::<Config>()?;
        Ok((c, warn))
    }
}

#[cfg(test)]
mod tests {
    use crate::{Config, SkimMode};

    #[test]
    fn a_good_file_has_no_warnings() {
        let (c, w) =
            Config::parse_lenient("[[skimmer]]\nmode = \"wspr\"\ndial = 7038600.0\n").unwrap();
        assert!(w.is_empty());
        assert_eq!(c.skimmer[0].mode, SkimMode::Wspr);
    }

    #[test]
    fn unknown_settings_are_left_out() {
        let (c, w) = Config::parse_lenient(
            "[spots.spothole]\nurl = \"x\"\n\n[station]\ncallsign = \"N0CALL\"\ncolour = 3\n\n\
             [[skimmer]]\nmode = \"ft8\"\ndial = 14074000.0\nprio = 1\n",
        )
        .unwrap();
        assert_eq!(
            w,
            [
                "unknown setting `spots`: ignored",
                "unknown setting `station.colour`: ignored",
                "unknown setting `skimmer[1].prio`: ignored",
            ]
        );
        assert_eq!(c.station.callsign, "N0CALL");
        assert_eq!(c.skimmer[0].dial, 14_074_000.0);
    }

    #[test]
    fn values_it_cant_take_fall_back_to_their_defaults() {
        let (c, w) = Config::parse_lenient(
            "[station]\ncallsign = \"N0CALL\"\nlocator = 42\n\n\
             [[skimmer]]\nmode = \"ft8\"\ndial = 7074000.0\nhours = 3\n\n\
             [[skimmer]]\nmode = \"morse\"\ndial = 7030000.0\n\n\
             [[skimmer]]\nmode = \"ft4\"\ndial = 7047500.0\nmetric = 5\n",
        )
        .unwrap();
        assert_eq!(w.len(), 3, "{w:?}");
        assert!(w[0].starts_with("`station.locator`: "), "{w:?}");
        assert!(w[0].ends_with("; ignored (the default holds)"), "{w:?}");
        assert!(w[1].starts_with("`skimmer[1]`: "), "{w:?}");
        assert!(w[2].starts_with("`skimmer[2]`: "), "{w:?}");
        assert!(w[2].ends_with("; this entry is ignored"), "{w:?}");
        assert_eq!(c.station.callsign, "N0CALL");
        assert_eq!(c.station.locator, "");
        let left: Vec<_> = c
            .skimmer
            .iter()
            .map(|s| (s.mode, s.dial, s.metric))
            .collect();
        assert_eq!(left, [(SkimMode::Ft4, 7_047_500.0, 5)]);
    }

    #[test]
    fn a_removed_setting_only_warns() {
        // `[station] gpsd` (removed 2026-12): the units' files still have it
        let (c, w) = Config::parse_lenient(
            "[station]\ncallsign = \"N0CALL\"\nlocator = \"FN42aa\"\ngpsd = \"\"\n",
        )
        .unwrap();
        assert_eq!(w, ["unknown setting `station.gpsd`: ignored"]);
        assert_eq!(c.station.locator, "FN42aa");
    }

    #[test]
    fn auth_and_syntax_errors_still_stop_it() {
        assert!(Config::parse_lenient("[station\ncallsign = 1").is_err());
        let e = Config::parse_lenient("[auth]\nadmin_hash = 5\n").unwrap_err();
        assert!(e.to_string().contains("auth.admin_hash"), "{e}");
        // an unknown key in [auth] is only left out
        let (_, w) = Config::parse_lenient("[auth]\nold_key = 1\n").unwrap();
        assert_eq!(w, ["unknown setting `auth.old_key`: ignored"]);
    }
}
