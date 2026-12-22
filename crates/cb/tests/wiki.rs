//! End-to-end tests of the wiki: types, relationships and `cb wiki`, on throwaway bases.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn cb(dir: &Path, args: &[&str]) -> Output {
    let home = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_cb"))
        .args(args)
        .current_dir(dir)
        .env_remove("CLOUDBASE_DIR")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("CODEX_HOME")
        .env_remove("CB_SESSION")
        .env_remove("XDG_STATE_HOME")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("HC_SOCKET")
        .env_remove("HC_TERMINAL_SOCKET")
        .env_remove("HC_TERMINAL_ID")
        .env("HOME", home.path())
        .env("NO_COLOR", "1")
        .output()
        .expect("cb runs")
}

fn text(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let o = cb(dir, args);
    assert!(o.status.success(), "cb {args:?} failed: {}", text(&o));
    text(&o)
}

fn fails(dir: &Path, args: &[&str]) -> String {
    let o = cb(dir, args);
    assert!(!o.status.success(), "cb {args:?} should fail: {}", text(&o));
    text(&o)
}

fn write(base: &Path, rel: &str, body: &str) {
    let p = base.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, body).unwrap();
}

fn read(base: &Path, rel: &str) -> String {
    fs::read_to_string(base.join(rel)).unwrap_or_else(|_| panic!("{rel} is missing"))
}

fn entry(id: &str, ty: &str, extra: &str) -> String {
    format!("---\nid: {id}\ntype: {ty}\ntitle: {id}\ncreated: 2026-01-01\nupdated: 2026-01-02\n{extra}---\n\nBody.\n")
}

fn base() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "config.yaml", "version: 1\n");
    d
}

fn wiki(id: &str, ty: &str, extra: &str) -> (String, String) {
    (format!("data/wiki/entries/{id}.md"), entry(id, ty, extra))
}

fn put(b: &Path, (rel, body): (String, String)) {
    write(b, &rel, &body);
}

#[test]
fn starter_base_has_the_wiki_and_its_rules() {
    let d = tempfile::tempdir().unwrap();
    let target = d.path().join("b");
    ok(d.path(), &["init", target.to_str().unwrap()]);
    for f in ["data/wiki/entries/.gitkeep", "data/wiki/sources/inbox/.gitkeep", "data/wiki/sources/research/.gitkeep", "data/wiki/RULES.md"]
    {
        assert!(target.join(f).exists(), "{f}");
    }
    ok(&target, &["lint", "--strict"]);
    let rules = ok(&target, &["wiki", "rules"]);
    assert!(rules.contains("Many small, linked entries") && rules.contains("these win"), "{rules}");
    assert!(ok(&target, &["help", "wiki"]).contains("# The wiki: `cb wiki`"));
    assert!(ok(&target, &["wiki"]).contains("cb wiki rules"));
    let types = ok(&target, &["types"]);
    assert!(types.contains("person") && types.contains("lives_in") && types.contains("home_of"), "{types}");
    assert!(ok(&target, &["types", "lives_in"]).contains("reverse:    home_of"));
    assert!(ok(&target, &["types", "profile"]).contains("profile < person < entity < entry"));
}

#[test]
fn existing_note_learning_and_profile_entries_still_pass() {
    let d = base();
    let b = d.path();
    put(b, wiki("someone", "profile", "sensitivity: personal\naliases: [Some One]\n"));
    put(b, wiki("someone-likes-plans", "note", "sensitivity: personal\nabout: [\"[[someone]]\"]\nrelated: [\"[[a-tool]]\"]\n"));
    put(b, wiki("a-tool-gotcha", "learning", "sensitivity: personal\nrelated: [\"[[a-tool]]\"]\ntags: [a, b]\n"));
    put(b, wiki("a-tool", "thing", "sensitivity: open\n"));
    let o = ok(b, &["lint", "--strict"]);
    assert!(o.contains("0 errors, 0 warnings"), "{o}");
}

#[test]
fn relationships_hold_links_of_the_right_types() {
    let d = base();
    let b = d.path();
    put(b, wiki("town", "place", "geo: { lat: 40.1, lon: -75.2, radius: 500 }\n"));
    put(b, wiki("a-note", "note", ""));
    put(b, wiki("pat", "person", "lives_in: \"[[town]]\"\nmember_of: [\"[[a-note]]\"]\n"));
    put(b, wiki("kim", "person", "lives_in: town\nhome_of: [\"[[town]]\"]\n"));
    put(b, wiki("odd-note", "note", "lives_in: \"[[town]]\"\n"));
    put(b, wiki("bad-place", "place", "geo: { lat: 200, lon: 0 }\n"));
    put(b, wiki("trip", "event", "start: 2026-05-02\nend: 2026-05-01\n"));
    let o = cb(b, &["lint"]);
    let t = text(&o);
    assert!(!o.status.success());
    assert!(t.contains("pat.md: `member_of` points at `group`, but [[a-note]] is a `note` [relation-to]"), "{t}");
    assert!(t.contains("kim.md: `lives_in` is a relationship, so it holds links"), "{t}");
    assert!(t.contains("kim.md: `home_of` is the computed reverse of `lives_in`"), "{t}");
    assert!(
        t.contains("odd-note.md: `lives_in` connects `person` or `group` to `place`, but this entry is a `note` [relation-from]"),
        "{t}"
    );
    assert!(t.contains("bad-place.md: `geo`: is not a place's position"), "{t}");
    assert!(t.contains("trip.md: end 2026-05-01 is before start 2026-05-02 [dates]"), "{t}");
    assert!(!t.contains("town.md"), "a good geo passes: {t}");

    // A base defines its own relationship and replaces an engine one; subtypes count.
    write(
        b,
        "data/types/city.md",
        "---\nid: city\ntype: type\ntitle: City\ncreated: 2026-01-01\nupdated: 2026-01-01\nextends: place\n---\n",
    );
    write(b, "data/types/relations/grew_up_in.md", "---\nid: grew_up_in\ntype: relation\ntitle: Grew up in\ncreated: 2026-01-01\nupdated: 2026-01-01\nfrom: [person]\nto: [place]\nreverse: where_grew_up\n---\n\nWhere someone grew up.\n");
    write(b, "data/types/relations/member_of.md", "---\nid: member_of\ntype: relation\ntitle: Member of\ncreated: 2026-01-01\nupdated: 2026-01-01\nfrom: []\nto: []\nreverse: has_member\n---\n\nLoose.\n");
    let d2 = base();
    let b2 = d2.path();
    for f in ["data/types/city.md", "data/types/relations/grew_up_in.md", "data/types/relations/member_of.md"] {
        write(b2, f, &read(b, f));
    }
    put(b2, wiki("big-city", "city", ""));
    put(b2, wiki("a-note", "note", ""));
    put(b2, wiki("pat", "person", "grew_up_in: \"[[big-city]]\"\nlives_in: [\"[[big-city]]\"]\nmember_of: [\"[[a-note]]\"]\n"));
    let o = ok(b2, &["lint", "--strict", "--verbose"]);
    assert!(o.contains("replaces the engine's `member_of` relation"), "{o}");
    assert!(ok(b2, &["types"]).contains("grew_up_in"));
    write(b2, "data/types/relations/clash.md", "---\nid: clash\ntype: relation\ntitle: Clash\ncreated: 2026-01-01\nupdated: 2026-01-01\nfrom: [nope]\nto: []\nreverse: home_of\n---\n");
    let t = fails(b2, &["lint"]);
    assert!(t.contains("both have the reverse `home_of`") && t.contains("connects type `nope`"), "{t}");
}

#[test]
fn capture_checks_duplicates_then_writes_small_entries() {
    let d = base();
    let b = d.path();
    let o = ok(b, &["wiki", "capture", "Sam Rivera", "A friend from school.", "--type", "person", "--alias", "Sammy"]);
    assert!(o.contains("Wrote data/wiki/entries/sam-rivera.md (person, private)"), "{o}");
    let sam = read(b, "data/wiki/entries/sam-rivera.md");
    assert!(sam.contains("sensitivity: private\naliases: [Sammy]\n---\n\n# Sam Rivera\n\nA friend from school.\n"), "{sam}");

    // A likely duplicate (a typo, a different case) is refused, with the candidates.
    let t = fails(b, &["wiki", "capture", "sam rivrea", "--type", "person"]);
    assert!(t.contains("sam-rivera") && t.contains("--update <id>"), "{t}");
    let t = fails(b, &["wiki", "capture", "Sammy", "--type", "person"]);
    assert!(t.contains("sam-rivera"), "an alias counts: {t}");
    // --force writes it anyway, with a qualifier on the clash.
    let o = ok(b, &["wiki", "capture", "Sam Rivera", "--type", "person", "--force", "--sensitivity", "personal"]);
    assert!(o.contains("sam-rivera-person.md (person, personal)"), "{o}");

    // --update merges links and appends text.
    ok(b, &["wiki", "capture", "Riverton", "--type", "place"]);
    let o = ok(b, &["wiki", "capture", "Sam", "Plays chess.", "--update", "sam-rivera", "--link", "lives_in=riverton", "--tag", "friends"]);
    assert!(o.contains("Updated data/wiki/entries/sam-rivera.md"), "{o}");
    let sam = read(b, "data/wiki/entries/sam-rivera.md");
    assert!(sam.contains("lives_in: [\"[[riverton]]\"]\n") && sam.contains("tags: [friends]\n"), "{sam}");
    assert!(sam.ends_with("A friend from school.\n\nPlays chess.\n"), "{sam}");
    assert!(ok(b, &["wiki", "capture", "Sam", "--update", "sam-rivera", "--tag", "friends"]).contains("nothing changed"));

    // Statements about someone, a health draft, and a relationship on the wrong type.
    ok(b, &["wiki", "capture", "Sam likes strong coffee", "--type", "preference", "--about", "sam-rivera"]);
    let o = ok(b, &["wiki", "capture", "Sam's knee surgery", "--type", "fact", "--area", "health", "--about", "sam-rivera"]);
    assert!(o.contains("private draft"), "{o}");
    let knee = read(b, "data/wiki/entries/sam-s-knee-surgery.md");
    assert!(knee.contains("sensitivity: private\ndraft: true\nareas: [health]\nabout: [\"[[sam-rivera]]\"]"), "{knee}");
    let t = fails(b, &["wiki", "capture", "Coffee place", "--type", "fact", "--link", "lives_in=riverton"]);
    assert!(t.contains("[relation-from]") && t.contains("Not written"), "{t}");
    assert!(!b.join("data/wiki/entries/coffee-place.md").exists());
    let t = fails(b, &["wiki", "capture", "X", "--type", "persn"]);
    assert!(t.contains("did you mean `person`"), "{t}");
    let t = fails(b, &["wiki", "capture", "X", "--type", "fact", "--link", "nope=riverton"]);
    assert!(t.contains("`nope` is not a relationship"), "{t}");

    // --json and --dry-run
    let o = ok(b, &["wiki", "capture", "An idea about gardens", "--type", "idea", "--inferred", "--dry-run", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&o).unwrap();
    assert_eq!(v["action"], "would-create");
    assert_eq!(v["draft"], true);
    assert!(!b.join("data/wiki/entries/an-idea-about-gardens.md").exists());
    ok(b, &["lint", "--strict"]);
}

#[test]
fn query_filters_by_type_field_link_and_text() {
    let d = base();
    let b = d.path();
    put(b, wiki("riverton", "place", "sensitivity: personal\n"));
    put(b, wiki("sam", "person", "sensitivity: private\nlives_in: [\"[[riverton]]\"]\ntags: [friends]\n"));
    put(b, wiki("sam-likes-tea", "preference", "sensitivity: personal\nabout: [\"[[sam]]\"]\nsignificance: high\n"));
    write(b, "notes/trip.md", &entry("trip", "note", "").replace("Body.", "Went to [[riverton]] by train."));
    let ids = |o: &str| {
        o.lines()
            .skip(1)
            .filter_map(|l| l.split_whitespace().next())
            .filter(|w| !w.starts_with('('))
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&ok(b, &["wiki", "query", "--type", "entity"])), ["riverton", "sam"]);
    assert_eq!(ids(&ok(b, &["wiki", "query", "--type", "statement", "--about", "sam"])), ["sam-likes-tea"]);
    assert_eq!(ids(&ok(b, &["wiki", "query", "--links-to", "riverton"])), ["sam", "trip"]);
    assert_eq!(ids(&ok(b, &["wiki", "query", "--links-to", "riverton", "--wiki"])), ["sam"]);
    assert_eq!(ids(&ok(b, &["wiki", "query", "--where", "lives_in=riverton"])), ["sam"]);
    assert_eq!(ids(&ok(b, &["wiki", "query", "-w", "significance=high", "--tag", "nope"])), Vec::<String>::new());
    assert_eq!(ids(&ok(b, &["wiki", "query", "-w", "!lives_in", "--type", "person"])), Vec::<String>::new());
    assert_eq!(ids(&ok(b, &["wiki", "query", "train"])), ["trip"]);
    assert_eq!(ids(&ok(b, &["wiki", "query", "--type", "entity", "--clearance", "personal"])), ["riverton"]);
    let v: serde_json::Value = serde_json::from_str(&ok(b, &["wiki", "query", "--type", "place", "--json"])).unwrap();
    assert_eq!(v[0]["reverses"]["home_of"][0], "sam");
    assert_eq!(v[0]["reverses"]["mentioned_by"][0], "trip");
    let show = ok(b, &["wiki", "show", "sam"]);
    assert!(show.contains("type:  person < entity < entry") && show.contains("described_by   sam-likes-tea"), "{show}");
    assert!(fails(b, &["wiki", "query", "--type", "nope"]).contains("not a type"));
}

#[test]
fn wiki_lint_reports_duplicates_orphans_and_oversized() {
    let d = base();
    let b = d.path();
    let titled =
        |id: &str, title: &str, extra: &str| entry(id, "fact", extra).replace(&format!("title: {id}\n"), &format!("title: {title}\n"));
    write(
        b,
        "data/wiki/entries/garden-shed-tools.md",
        &titled("garden-shed-tools", "Garden shed tools", "related: [\"[[tools-of-the-garden-shed]]\"]\n"),
    );
    write(b, "data/wiki/entries/tools-of-the-garden-shed.md", &titled("tools-of-the-garden-shed", "Tools of the garden shed", ""));
    write(b, "data/wiki/entries/lonely.md", &titled("lonely", "Something unrelated", "draft: true\n"));
    write(
        b,
        "data/wiki/entries/long.md",
        &entry("long", "idea", "related: [\"[[lonely]]\", \"[[missing]]\"]\n").replace("Body.", &"word ".repeat(450)),
    );
    write(b, "data/types/recipe.md", "---\nid: recipe\ntype: type\ntitle: Recipe\ncreated: 2026-01-01\nupdated: 2026-01-01\n---\n");
    write(b, "data/types/ideas.md", "---\nid: ideas\ntype: type\ntitle: Ideas\ncreated: 2026-01-01\nupdated: 2026-01-01\n---\n");
    let o = ok(b, &["wiki", "lint"]);
    assert!(o.contains("garden-shed-tools.md: looks like the same thing as `tools-of-the-garden-shed`"), "{o}");
    assert!(o.contains("long.md: 450 words") && o.contains("[oversized]"), "{o}");
    assert!(o.contains("long.md: [[missing]] points at no entry"), "{o}");
    assert!(o.contains("lonely.md: a draft"), "{o}");
    assert!(o.contains("no entry has type `recipe`") && o.contains("types `idea` and `ideas` look like the same thing"), "{o}");
    write(b, "data/wiki/entries/alone.md", &entry("alone", "fact", ""));
    assert!(ok(b, &["wiki", "lint"]).contains("alone.md: links to nothing and nothing links to it"));
    let v: serde_json::Value = serde_json::from_str(&ok(b, &["wiki", "lint", "--json"])).unwrap();
    assert!(v.as_array().unwrap().iter().any(|f| f["rule"] == "duplicate"));
    fails(b, &["wiki", "lint", "--strict"]);
}

#[test]
fn rename_is_a_dry_run_until_applied_and_rewrites_every_link() {
    let d = base();
    let b = d.path();
    put(b, wiki("old-name", "person", "aliases: [Oldie]\n"));
    write(
        b,
        "data/wiki/entries/fan.md",
        &entry("fan", "fact", "about: [\"[[old-name]]\"]\n")
            .replace("Body.", "See [[old-name|them]], [[Old-Name#Bio]] and [[data/wiki/entries/old-name]].\nNot `[[old-name]]`."),
    );
    write(b, "notes/n.md", &entry("n", "note", "related: [\"[[old-name]]\"]\n"));
    write(b, "data/wiki/sources/inbox/raw.md", "Mentions [[old-name]] but is never edited.\n");
    let before = read(b, "data/wiki/entries/fan.md");
    let o = ok(b, &["wiki", "rename", "old-name", "new-name", "--title", "New Name"]);
    assert!(o.contains("Dry run") && o.contains("5 links in 2 files") && o.contains("Nothing changed"), "{o}");
    assert_eq!(read(b, "data/wiki/entries/fan.md"), before);

    let o = ok(b, &["wiki", "rename", "old-name", "new-name", "--title", "New Name", "--apply"]);
    assert!(o.contains("no link broke"), "{o}");
    assert!(!b.join("data/wiki/entries/old-name.md").exists());
    let me = read(b, "data/wiki/entries/new-name.md");
    assert!(me.contains("id: new-name\n") && me.contains("title: New Name\n") && me.contains("aliases: [Oldie, old-name]"), "{me}");
    let fan = read(b, "data/wiki/entries/fan.md");
    assert!(
        fan.contains("about: [\"[[new-name]]\"]")
            && fan.contains("See [[new-name|them]], [[new-name#Bio]] and [[data/wiki/entries/new-name]]."),
        "{fan}"
    );
    assert!(fan.contains("Not `[[old-name]]`."), "code is left alone: {fan}");
    assert!(read(b, "notes/n.md").contains("[[new-name]]"));
    assert_eq!(read(b, "data/wiki/sources/inbox/raw.md"), "Mentions [[old-name]] but is never edited.\n");
    assert!(read(b, "data/wiki/log.md").contains("rename | old-name → new-name"));
    ok(b, &["lint", "--strict"]);

    assert!(fails(b, &["wiki", "rename", "new-name", "fan"]).contains("already names"));
    assert!(fails(b, &["wiki", "rename", "new-name", "Bad_Id"]).contains("is not an id"));
    assert!(fails(b, &["wiki", "rename", "nobody", "x"]).contains("no entry has the id"));
}

#[test]
fn index_is_generated_and_never_overwrites_a_hand_written_one() {
    let d = base();
    let b = d.path();
    put(b, wiki("town", "place", "sensitivity: personal\n"));
    put(b, wiki("kim", "person", "sensitivity: private\n"));
    put(b, wiki("kim-likes-tea", "preference", "sensitivity: personal\n"));
    put(b, wiki("misc", "note", "sensitivity: open\n"));
    let o = ok(b, &["wiki", "index"]);
    assert!(o.contains("4 entries of 4 types"), "{o}");
    let idx = read(b, "data/wiki/index.md");
    assert!(idx.contains("generated: cb wiki index"), "{idx}");
    assert!(idx.contains("## Entities\n\n### Person (1)\n\n- and 1 private"), "{idx}");
    assert!(idx.contains("### Place (1)\n\n- [[town|town]]") && idx.contains("## Statements") && idx.contains("## Other entries"), "{idx}");
    assert!(!idx.contains("[[kim|"), "private entries are not named");
    assert!(ok(b, &["wiki", "index"]).contains("up to date"));
    assert!(ok(b, &["wiki", "index", "--check"]).contains("up to date"));
    assert_eq!(read(b, "data/wiki/log.md").matches("] index |").count(), 1, "an unchanged index is not logged again");
    ok(b, &["lint", "--strict"]);
    put(b, wiki("more", "fact", "sensitivity: open\n"));
    fails(b, &["wiki", "index", "--check"]);
    ok(b, &["wiki", "index"]);
    assert_eq!(read(b, "data/wiki/log.md").matches("] index |").count(), 2);

    write(
        b,
        "data/wiki/index.md",
        "---\nid: wiki-index\ntype: index\ntitle: Mine\ncreated: 2026-01-01\nupdated: 2026-01-01\n---\n\nHand-written.\n",
    );
    let t = fails(b, &["wiki", "index"]);
    assert!(t.contains("not written by cb wiki index"), "{t}");
    assert!(read(b, "data/wiki/index.md").contains("Hand-written."));
}

#[test]
fn ingest_lists_the_inbox_and_changes_nothing() {
    let d = base();
    let b = d.path();
    assert!(ok(b, &["wiki", "ingest"]).contains("cb setup"));
    write(b, "data/wiki/sources/inbox/.gitkeep", "");
    assert!(ok(b, &["wiki", "ingest"]).contains("Nothing waits"));
    write(b, "data/wiki/sources/inbox/chat.txt", "hello\n");
    let o = ok(b, &["wiki", "ingest"]);
    assert!(o.contains("1 source waits") && o.contains("data/wiki/sources/inbox/chat.txt") && o.contains("cb wiki capture"), "{o}");
    let v: serde_json::Value = serde_json::from_str(&ok(b, &["wiki", "ingest", "--json"])).unwrap();
    assert_eq!(v["files"][0]["path"], "data/wiki/sources/inbox/chat.txt");
    assert_eq!(read(b, "data/wiki/sources/inbox/chat.txt"), "hello\n");
}

#[test]
fn setup_creates_wiki_folders_and_doctor_reports_wiki_health() {
    let d = base();
    let b = d.path();
    assert!(Command::new("git").args(["init", "-q"]).current_dir(b).status().unwrap().success());
    let o = ok(b, &["setup", "--node", "box", "--dry-run"]);
    assert!(o.contains("would create data/wiki/entries, data/wiki/sources/inbox, data/wiki/sources/research"), "{o}");
    assert!(!b.join("data/wiki/entries").exists());
    ok(b, &["setup", "--node", "box"]);
    assert!(b.join("data/wiki/sources/inbox/.gitkeep").exists());
    assert!(ok(b, &["setup", "--node", "box"]).contains("data/wiki/ has entries/"));
    put(b, wiki("alone", "fact", "related: [\"[[ghost]]\"]\n"));
    let o = text(&cb(b, &["doctor"]));
    assert!(o.contains("Wiki (cb help wiki)") && o.contains("no data/wiki/index.md yet"), "{o}");
    assert!(o.contains("cb wiki lint: 1 entries, 1 broken links"), "{o}");
}
