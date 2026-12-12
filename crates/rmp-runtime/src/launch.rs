//! Launch arguments: `key=value` words. `rmp-*` keys are the runtime's and are removed before the app sees
//! them. Words starting with `-` (Xcode and LaunchServices noise such as `-psn_0_123`,
//! `-NSDocumentRevisionsDebugMode YES`) are dropped, together with their following value when that value has
//! no `=`.

/// App-defined launch args, in order. A bare word is a key with value `""`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchArgs {
    pairs: Vec<(String, String)>,
}

impl LaunchArgs {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.pairs
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// Present and not `"0"` / `"false"`.
    pub fn flag(&self, key: &str) -> bool {
        matches!(self.get(key), Some(v) if v != "0" && !v.eq_ignore_ascii_case("false"))
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.pairs.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }
}

/// Where `rmp-panic=` makes the runtime panic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PanicPoint {
    Init,
    Start,
    Action,
    Effect,
}

impl PanicPoint {
    pub(crate) fn name(self) -> &'static str {
        match self {
            PanicPoint::Init => "init",
            PanicPoint::Start => "start",
            PanicPoint::Action => "action",
            PanicPoint::Effect => "effect",
        }
    }
}

/// The `rmp-*` args the runtime acts on.
#[derive(Debug, Clone, Default)]
pub(crate) struct RuntimeArgs {
    pub ephemeral: bool,
    pub dispatch: Vec<String>,
    pub dump_state: bool,
    pub launch_id: Option<String>,
    pub panic: Option<PanicPoint>,
    /// Problems to record in diagnostics (unknown `rmp-panic` value and the like).
    pub notes: Vec<String>,
}

pub(crate) fn parse(raw: &[String]) -> (LaunchArgs, RuntimeArgs) {
    let mut app = LaunchArgs::default();
    let mut rt = RuntimeArgs::default();
    let mut i = 0;
    while i < raw.len() {
        let word = &raw[i];
        i += 1;
        if word.starts_with('-') {
            if !word.contains('=')
                && i < raw.len()
                && !raw[i].starts_with('-')
                && !raw[i].contains('=')
            {
                i += 1; // its value
            }
            continue;
        }
        let (k, v) = match word.split_once('=') {
            Some((k, v)) => (k.to_owned(), v.to_owned()),
            None => (word.clone(), String::new()),
        };
        if let Some(name) = k.strip_prefix("rmp-") {
            let on = v != "0" && !v.eq_ignore_ascii_case("false");
            match name {
                "ephemeral" => rt.ephemeral = on,
                "dispatch" => rt.dispatch.push(v),
                "dump-state" => rt.dump_state = on,
                "launch-id" => rt.launch_id = Some(v),
                "panic" => {
                    rt.panic = match v.as_str() {
                        "init" => Some(PanicPoint::Init),
                        "start" => Some(PanicPoint::Start),
                        "action" => Some(PanicPoint::Action),
                        "effect" => Some(PanicPoint::Effect),
                        other => {
                            rt.notes.push(format!("unknown rmp-panic value {other:?}"));
                            None
                        }
                    }
                }
                // rmp-data-dir is handled by the generated Swift; anything else is ignored.
                _ => {}
            }
            continue;
        }
        app.pairs.push((k, v));
    }
    (app, rt)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn strips_rmp_and_dash_args() {
        let (app, rt) = parse(&s(&[
            "-psn_0_12345",
            "-NSDocumentRevisionsDebugMode",
            "YES",
            "-AppleLanguages",
            "(en)",
            "screen=settings",
            "verbose",
            "rmp-ephemeral=1",
            "rmp-dispatch=\"Increment\"",
            "rmp-dispatch={\"AddItem\":{\"title\":\"a=b\"}}",
            "rmp-launch-id=abc",
            "rmp-dump-state=1",
            "rmp-panic=start",
            "rmp-data-dir=/tmp/x",
        ]));
        assert_eq!(
            app.iter().collect::<Vec<_>>(),
            vec![("screen", "settings"), ("verbose", "")]
        );
        assert!(app.flag("verbose"), "a bare word is a present flag");
        assert!(rt.ephemeral && rt.dump_state);
        assert_eq!(
            rt.dispatch,
            vec!["\"Increment\"", "{\"AddItem\":{\"title\":\"a=b\"}}"]
        );
        assert_eq!(rt.launch_id.as_deref(), Some("abc"));
        assert_eq!(rt.panic, Some(PanicPoint::Start));
    }

    #[test]
    fn flag_semantics() {
        let (app, _) = parse(&s(&["a=1", "b=0", "c=false", "d=yes"]));
        assert!(
            app.flag("a") && !app.flag("b") && !app.flag("c") && app.flag("d") && !app.flag("zz")
        );
        assert_eq!(app.get("d"), Some("yes"));
    }

    #[test]
    fn dash_arg_with_equals_value_keeps_next_word() {
        let (app, _) = parse(&s(&["-flag", "k=v"]));
        assert_eq!(app.get("k"), Some("v"));
    }
}
