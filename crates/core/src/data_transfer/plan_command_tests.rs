use super::*;
use crate::config::model::SavedCommand;

fn command(n: u32, name: &str, text: &str) -> Node {
    Node::Command(SavedCommand {
        id: id(n),
        name: name.into(),
        project_id: None,
        parent_id: None,
        text: text.into(),
        description: None,
    })
}

fn texts(out: &Outcome) -> Vec<(&str, &str)> {
    let commands = out.result.nodes.iter().filter_map(Node::as_command);
    let mut list: Vec<_> = commands
        .map(|c| (c.name.as_str(), c.text.as_str()))
        .collect();
    list.sort_unstable();
    list
}

fn here() -> ConfigFile {
    local(
        vec![],
        vec![],
        vec![
            host(1, "logs", None, None),
            command(2, "logs", "old"),
            command(3, "same", "same"),
            command(4, "only here", "x"),
        ],
    )
}

fn theirs() -> DataFile {
    let data = local(
        vec![secret("pw")],
        vec![],
        vec![
            command(12, "logs", "secret-looking {{pw}} {{nowhere}}"),
            command(3, "same", "same"),
            command(14, "new", "y"),
        ],
    );
    file(FileScope::Home, &data, vec![])
}

#[test]
fn a_merge_updates_and_shows_no_text() {
    let out = run(&here(), &theirs(), Strategy::Merge);
    let r = row(&out, ItemKind::Command);
    assert_eq!((r.added, r.updated, r.unchanged), (1, 1, 1));
    assert_eq!(
        texts(&out),
        [
            ("logs", "secret-looking {{pw}} {{nowhere}}"),
            ("new", "y"),
            ("only here", "x"),
            ("same", "same"),
        ]
    );
    assert!(out.result.command(&id(2)).is_some(), "keeps its id here");
    let kinds: Vec<_> = out
        .plan
        .items
        .iter()
        .filter(|i| i.kind == ItemKind::Command)
        .collect();
    assert_eq!(kinds.len(), 1);
    assert_eq!(kinds[0].changes.len(), 1);
    let change = &kinds[0].changes[0];
    assert_eq!(change.field, Field::Command);
    assert!(change.from == "" && change.to == "");
    let plan = serde_json::to_string(&out.plan).unwrap();
    assert!(!plan.contains("secret-looking"));
    assert!(out.plan.needs_secret.is_empty() && out.plan.undefined_variables.is_empty());
}

#[test]
fn a_replace_removes_and_keep_both_renames() {
    let replaced = run(&here(), &theirs(), Strategy::Replace);
    let r = row(&replaced, ItemKind::Command);
    assert_eq!((r.added, r.updated, r.removed), (1, 1, 1));
    assert_eq!(texts(&replaced).len(), 3);

    let both = run(&here(), &theirs(), Strategy::Duplicate);
    assert_eq!(row(&both, ItemKind::Command).copied, 2);
    let list = texts(&both);
    assert!(list.contains(&("logs", "old")));
    assert!(list.contains(&("logs (imported)", "secret-looking {{pw}} {{nowhere}}")));
    assert_eq!(list.len(), 6);
}

#[test]
fn a_changed_description_is_a_change() {
    let described = |text: &str| {
        let mut n = command(2, "logs", "x");
        if let Node::Command(c) = &mut n {
            c.description = Some(text.into());
        }
        local(vec![], vec![], vec![n])
    };
    let f = file(FileScope::Home, &described("b"), vec![]);
    let out = run(&described("a"), &f, Strategy::Merge);
    assert_eq!(out.plan.items[0].changes[0].field, Field::Command);
}
