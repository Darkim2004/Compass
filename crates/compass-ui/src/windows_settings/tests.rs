use super::*;

fn entry(identity: &str, name: &str, words: &str) -> String {
    styled("Segoe Fluent Icons", "\u{E7F4}", identity, name, words)
}

fn styled(font: &str, glyph: &str, identity: &str, name: &str, words: &str) -> String {
    format!(
        "<SearchableContent ExcludeWithFeature=\"Some\">
            <Filename>AAA</Filename>
            <ApplicationInformation>
                <FontFamily>{font}</FontFamily>
                <Glyph>{glyph}</Glyph>
                <GlyphRtl>\u{E700}</GlyphRtl>
            </ApplicationInformation>
            <SettingIdentity>
                {identity}
            </SettingIdentity>
            <SettingInformation>
                <Description>{name}</Description>
                <HighKeywords>{words}</HighKeywords>
            </SettingInformation>
        </SearchableContent>"
    )
}

fn nodes(path: &[(&str, &str)]) -> String {
    let nodes: String = path
        .iter()
        .map(|(kind, id)| format!("<Node Type=\"{kind}\">{id}</Node>\n"))
        .collect();
    format!("<Path>\n{nodes}</Path>")
}

fn paths(paths: &[String]) -> String {
    format!("<SettingPaths>{}</SettingPaths>", paths.concat())
}

fn settings(entries: &[String]) -> WindowsSettings {
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<PCSettings>\n{}\n</PCSettings>",
        entries.join("\n")
    );
    build(&xml, true, |text| {
        (!text.is_empty() && !text.starts_with('@')).then(|| text.to_owned())
    })
    .unwrap()
}

fn ids(settings: &WindowsSettings) -> Vec<&str> {
    settings.all.iter().map(|one| one.id.as_str()).collect()
}

#[test]
fn the_three_shapes_of_the_catalogue_give_the_same_settings() {
    let by_nodes = [
        entry(&paths(&[nodes(&[("Page", "Mouse")])]), "Mouse", ""),
        entry(
            &paths(&[nodes(&[
                ("Page", "Mouse"),
                ("Group", "Pointer"),
                ("Group", "Speed"),
                ("Setting", "Mouse_Speed"),
            ])]),
            "Mouse pointer speed",
            "",
        ),
        entry(
            &paths(&[nodes(&[("Page", "Mouse"), ("Group", "Pointer")])]),
            "Pointer",
            "",
        ),
    ];
    let page = "<PageID>Mouse</PageID>";
    let setting =
        "<SettingID>Mouse_Speed</SettingID><GroupID>Pointer</GroupID><PolicyIds>x</PolicyIds>";
    let group = "<GroupID>Pointer</GroupID>";
    let by_tags = |wrap: &dyn Fn(String) -> String| {
        [
            entry(&wrap(page.to_owned()), "Mouse", ""),
            entry(&wrap(format!("{page}{setting}")), "Mouse pointer speed", ""),
            entry(&wrap(format!("{page}{group}")), "Pointer", ""),
        ]
    };
    let expected = settings(&by_nodes);
    assert_eq!(
        ids(&expected),
        ["Mouse", "Mouse/Mouse_Speed", "Mouse/Pointer"]
    );
    assert_eq!(expected.all[1].page_name.as_deref(), Some("Mouse"));
    assert_eq!(expected.all[0].kind(), Kind::Page);
    assert_eq!(expected.all[1].kind(), Kind::Single);
    assert_eq!(expected.all[0].page_name, None);
    let in_paths = settings(&by_tags(&|tags| paths(&[format!("<Path>{tags}</Path>")])));
    assert_eq!(in_paths.all, expected.all);
    assert_eq!(settings(&by_tags(&|tags| tags)).all, expected.all);
}

#[test]
fn the_variants_of_one_setting_become_one() {
    let mouse = paths(&[nodes(&[("Page", "Mouse"), ("Setting", "Speed")])]);
    let both = paths(&[
        nodes(&[("Page", "Mouse"), ("Setting", "Speed")]),
        nodes(&[("Page", "Devices"), ("Setting", "Speed")]),
    ]);
    let settings = settings(&[
        entry(&mouse, "Mouse speed", "cursor; pointer ;"),
        entry(&both, "Pointer speed", "pointer;;arrow"),
        entry(&mouse, "Mouse speed", ""),
        entry(&mouse, "@{unresolved}", "never"),
    ]);
    assert_eq!(ids(&settings), ["Mouse/Speed"]);
    let speed = settings.get("Mouse/Speed").unwrap();
    assert_eq!(speed.names, ["Mouse speed", "Pointer speed"]);
    assert_eq!(speed.words, ["cursor", "pointer", "arrow"]);
    assert_eq!(speed.places().len(), 2);
    assert_eq!(settings.get("Mouse"), None);
}

#[test]
fn what_cannot_be_opened_or_named_is_left_out() {
    let settings = settings(&[
        entry(
            "<DeepLink>control.exe</DeepLink><PageID>Classic</PageID>",
            "Classic",
            "",
        ),
        entry("", "Nowhere", ""),
        entry("<PageID>Mouse&amp;target=x</PageID>", "Entity", ""),
        entry("<PageID>Mouse x=y</PageID>", "Space", ""),
        entry(
            "<PageID>Mouse</PageID><SettingID>a/b</SettingID>",
            "Slash",
            "",
        ),
        entry("<PageID>Unnamed</PageID>", "@{unresolved}", "word"),
        entry("<PageID>Sound</PageID>", "Sound", ""),
    ]);
    assert_eq!(ids(&settings), ["Sound"]);
}

#[test]
fn the_page_is_asked_for_first_and_the_best_place_last() {
    let of =
        |paths_of: &[String]| settings(&[entry(&paths(paths_of), "Name", "")]).all[0].requests();
    assert_eq!(of(&[nodes(&[("Page", "Mouse")])]), ["page=Mouse"]);
    assert_eq!(
        of(&[nodes(&[("Page", "Mouse"), ("Setting", "Speed")])]),
        ["page=Mouse", "page=Mouse&target=Speed"]
    );
    assert_eq!(
        of(&[
            nodes(&[("Page", "First"), ("Setting", "One")]),
            nodes(&[("Page", "Second"), ("Group", "Two")]),
            nodes(&[("Page", "Third")]),
        ]),
        [
            "page=Third",
            "page=Second",
            "page=First",
            "page=Second&target=Two",
            "page=First&target=One",
        ]
    );
    assert_eq!(
        of(&[
            nodes(&[("PageGroup", "Privacy")]),
            nodes(&[("PageGroup", "Privacy2")]),
        ]),
        ["pagegroup=Privacy2", "pagegroup=Privacy"]
    );
    let old_shape = "<SettingPaths><Path><PageGroupID>Network</PageGroupID></Path></SettingPaths>";
    let network = settings(&[entry(old_shape, "Network", "")]);
    assert_eq!(network.all[0].requests(), ["pagegroup=Network"]);
    assert_eq!(network.all[0].kind(), Kind::Page);
}

#[test]
fn a_symbol_no_font_can_draw_is_the_gear() {
    let symbol = |font: &str, glyph: &str, own_font_exists: bool| {
        let xml = styled(font, glyph, "<PageID>Mouse</PageID>", "Mouse", "");
        build(&xml, own_font_exists, |text| Some(text.to_owned()))
            .unwrap()
            .all[0]
            .symbol
            .unwrap()
    };
    let gear = Symbol {
        glyph: '\u{E713}',
        own_font: false,
    };
    let shown = |own_font| Symbol {
        glyph: '\u{E7F4}',
        own_font,
    };
    assert_eq!(
        symbol("Segoe Fluent Icons", "\u{E7F4}", false),
        shown(false)
    );
    assert_eq!(symbol("Segoe MDL2 Assets", "\u{E7F4}", false), shown(false));
    assert_eq!(
        symbol("Settings Fluent Icons", "\u{E7F4}", true),
        shown(true)
    );
    assert_eq!(symbol("Settings Fluent Icons", "\u{E7F4}", false), gear);
    assert_eq!(symbol("HoloLens MDL2 Assets", "\u{E7F4}", true), gear);
    assert_eq!(symbol("Segoe Fluent Icons", "", true), gear);
}

#[test]
fn a_row_path_carries_the_id_and_nothing_else_does() {
    let settings = settings(&[entry("<PageID>Mouse</PageID>", "Mouse", "")]);
    let path = settings.all[0].path();
    assert_eq!(path, "settings:Mouse");
    assert_eq!(id_of(&path), Some("Mouse"));
    assert_eq!(id_of("C:\\settings:Mouse"), None);
    assert_eq!(id_of("shell:AppsFolder\\Chrome"), None);
}

#[test]
fn broken_xml_is_an_error() {
    assert!(build("<PCSettings><SearchableContent></Wrong>", true, |_| None).is_err());
}
