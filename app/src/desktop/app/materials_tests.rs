fn open_materials(mut app: App, counts: Vec<(String, u64)>) -> Runtime<App> {
    app.preferences = Preferences::default();
    app.sidebar.set_open(false);
    app.materials = crate::ui::materials::Materials::from_counts(counts);
    app.materials.open = false;
    app.preview = Preview::Ready(Metadata {
        block_count: app.materials.list.total() as i64,
        ..metadata(0)
    });
    let mut rt = runtime(app);
    rt.on_key = Some(App::key);
    rt.set_system_reduced_motion(true);
    draw(&mut rt);
    let viewport = rt.presented(VIEWPORT).unwrap().0;
    click(&mut rt, "toggle-materials");
    assert!(rt.find("materials-panel").is_some());
    assert_eq!(rt.presented(VIEWPORT).unwrap().0, viewport);
    rt
}

#[test]
fn information_shows_whole_selection_and_shares_the_materials_slot() {
    let mut rt = open_materials(
        ready_app(Some(LayerRange::new(4, 12))),
        vec![("minecraft:stone".into(), 64)],
    );
    let viewport = rt.presented(VIEWPORT).unwrap().0;
    rt.update(|s, _| {
        let Preview::Ready(data) = &mut s.preview else {
            unreachable!()
        };
        let info = data.details.as_mut().unwrap();
        info.dimensions = Some([24, 80, 32]);
        info.data_version = Some(4189);
    });
    draw(&mut rt);
    click(&mut rt, "toggle-information");
    assert!(rt.find("materials-panel").is_none());
    assert_eq!(rt.presented(VIEWPORT).unwrap().0, viewport);
    assert!(rt.find("copy-occupied").is_some());
    click(&mut rt, "copy-dimensions");
    assert_eq!(
        rt.take_copy_request().unwrap().content().text(),
        "24 × 80 × 32"
    );
    click(&mut rt, "copy-minecraft-version");
    assert_eq!(rt.take_copy_request().unwrap().content().text(), "1.21.4");
    click(&mut rt, "toggle-technical");
    assert!(rt.find("copy-triangles").is_some());
    click(&mut rt, "toggle-materials");
    assert!(rt.find("information-panel").is_none());
    assert!(rt.find("materials-panel").is_some());
    rt.set_viewport((480.0, 380.0), 1.0);
    draw(&mut rt);
    assert!(rt.find("schematic-dimensions").is_none());
    click(&mut rt, "toggle-information");
    assert!(rt.find("information-panel").is_some());
    press(&mut rt, Key::Escape);
    assert!(rt.find("information-panel").is_none());
    assert_eq!(rt.state.section(), Some(LayerRange::new(4, 12)));
}

#[test]
fn materials_copy_follows_the_filtered_and_sorted_rows() {
    let mut rt = open_materials(
        ready_app(None),
        vec![
            ("minecraft:oak_log".into(), 128),
            ("minecraft:stone".into(), 320),
            ("minecraft:oak_stairs".into(), 64),
            ("minecraft:oak_planks".into(), 193),
        ],
    );
    let names = |rt: &Runtime<App>| {
        rt.elements()
            .into_iter()
            .filter_map(|e| e.text)
            .filter(|name| name == "Stone" || name.starts_with("Oak "))
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&rt), ["Stone", "Oak Planks", "Oak Log", "Oak Stairs"]);
    click(&mut rt, "materials-search");
    press(&mut rt, Key::Text("oak".into()));
    assert_eq!(names(&rt), ["Oak Planks", "Oak Log", "Oak Stairs"]);
    click(&mut rt, "materials-sort-count");
    assert_eq!(names(&rt), ["Oak Stairs", "Oak Log", "Oak Planks"]);
    click(&mut rt, "materials-sort-name");
    assert_eq!(names(&rt), ["Oak Log", "Oak Planks", "Oak Stairs"]);
    click(&mut rt, "materials-copy");
    let write = rt.take_copy_request().expect("a clipboard write");
    assert_eq!(
        write.content().text().lines().skip(1).collect::<Vec<_>>(),
        [
            "Oak Log\tminecraft:oak_log\t128\t2",
            "Oak Planks\tminecraft:oak_planks\t193\t3 + 1",
            "Oak Stairs\tminecraft:oak_stairs\t64\t1",
        ]
    );
}

#[test]
fn materials_scroll_independently_while_the_camera_remains_interactive() {
    use rune::PointerButton;

    let counts = (0..40).map(|i| (format!("example:block_{i}"), 1)).collect();
    let mut rt = open_materials(ready_app(None), counts);
    let wheel = |x, y, dy| WheelEvent::new(0.0, dy).at(x, y).notch(true);
    let initial = camera_projection(&rt.state);
    let (x, y) = rt.find("materials-scroll").unwrap();
    rt.wheel_event(wheel(x, y, 48.0));
    draw(&mut rt);
    assert!(projections_match(initial, camera_projection(&rt.state)));
    rt.wheel_event(wheel(x, y, -96.0));
    draw(&mut rt);
    // Let the list's wheel gesture expire before starting a new one over the viewport.
    rt.frame(1.0);
    assert!(rt.scroll_offset_f64("materials-scroll").unwrap().1 > 0.0);
    assert!(projections_match(initial, camera_projection(&rt.state)));

    let (x, y) = rt.find(VIEWPORT).unwrap();
    rt.pointer_move(x, y);
    rt.wheel_event(wheel(x, y, -48.0));
    draw(&mut rt);
    assert!(!projections_match(initial, camera_projection(&rt.state)));
    for button in [PointerButton::Primary, PointerButton::Middle] {
        let before = camera_projection(&rt.state);
        rt.pointer_move(x, y);
        rt.button_down(x, y, button);
        rt.frame(0.0);
        rt.pointer_move(x + 40.0, y + 25.0);
        rt.frame(0.0);
        rt.button_up(x + 40.0, y + 25.0, button);
        draw(&mut rt);
        assert!(!projections_match(before, camera_projection(&rt.state)));
    }
    assert!(rt.find("materials-panel").is_some());
}

#[test]
fn materials_dismiss_without_closing_the_preview() {
    let mut rt = open_materials(ready_app(None), vec![("minecraft:stone".into(), 64)]);
    click(&mut rt, "materials-search");
    press(&mut rt, Key::Text("sto".into()));
    press(&mut rt, Key::Escape);
    assert!(rt.find("materials-panel").is_none());
    for close in ["materials-close", "toggle-materials"] {
        click(&mut rt, "toggle-materials");
        assert!(rt.find("materials-panel").is_some());
        click(&mut rt, close);
        assert!(rt.find("materials-panel").is_none());
    }
    assert_eq!(rt.state.active, Some(0));
}

#[test]
fn materials_depend_on_streaming_not_the_camera_mode() {
    let mut rt = open_materials(world_app(Some(64)), vec![("minecraft:stone".into(), 64)]);
    rt.update(|s, _| {
        s.streamer = Some(world::Streamer::idle(s.load_id, &[(64.0, false)]));
        s.preview = Preview::Ready(Metadata {
            block_count: 1_234_567,
            triangle_count: 98_765,
            ..metadata(0)
        });
    });
    draw(&mut rt);
    assert!(rt.find("toggle-materials").is_none());
    assert!(rt.find("toggle-information").is_none());
    assert!(rt.find("materials-panel").is_none());
    let elements = rt.elements();
    for label in ["1,234,567 blocks", "98,765 triangles"] {
        assert!(elements.iter().any(|e| e.text.as_deref() == Some(label)));
    }
}

#[test]
fn switching_tabs_discards_the_previous_materials() {
    let mut app = ready_app(None);
    let other = app.add_tab(file("other.nbt"), None);
    let mut rt = open_materials(app, vec![("minecraft:stone".into(), 64)]);
    click(&mut rt, &format!("t-{other}"));
    assert_eq!(rt.state.active, Some(other));
    rt.update(|s, _| s.preview = Preview::Ready(metadata(0)));
    draw(&mut rt);
    assert!(rt.find("materials-panel").is_none());
    click(&mut rt, "toggle-materials");
    assert!(rt.find("materials-panel").is_some());
    assert!(
        !rt.elements()
            .iter()
            .any(|e| e.text.as_deref() == Some("Stone"))
    );
}
