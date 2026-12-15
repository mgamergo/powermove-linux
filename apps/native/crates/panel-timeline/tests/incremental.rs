//! The index an edit updates is the index a fresh read gives, and it shares
//! every layer the edit did not touch.
use std::sync::Arc;

use pm_kernel::commands::properties::SetProperty;
use pm_kernel::commands::{KeyframeCommand, PropertyCommand};
use pm_kernel::*;
use pm_panel_timeline::{TimelineIndex, TimelineModel};

#[test]
fn large_indexes_keep_the_first_valid_layer_and_its_source_position() {
    let mut project = synthetic::project(400);
    let layers = project
        .as_object_mut()
        .unwrap()
        .get_mut("layers")
        .unwrap()
        .as_array_mut()
        .unwrap();
    layers.insert(0, pm_model::json::parse(r#"{"id":"L3","dur":-1}"#).unwrap());
    layers.push(pm_model::json::parse(r#"{"id":"L3","name":"later duplicate","dur":4}"#).unwrap());

    let store = DocumentStore::new_untitled(project);
    let index = TimelineIndex::from_snapshot(&store.snapshot());
    let expected = synthetic::main_layer_ids(400);
    assert!(index.layers.iter().map(|layer| &layer.id).eq(&expected));
    for id in expected {
        let source = index.source_layer(&id).unwrap();
        assert_eq!(source.get("id").unwrap().as_str(), Some(id.as_str()));
        let layer = index.layer(&id).unwrap();
        assert_eq!(source.get("dur").unwrap().as_f64(), Some(layer.duration));
        assert_eq!(
            source.get("name").unwrap().as_js_string(),
            Some(&layer.name)
        );
    }
    assert_ne!(index.layer("L3").unwrap().name, "later duplicate");
}

#[test]
fn stored_key_payloads_share_the_document_until_an_edit_needs_a_value() {
    let actor = KernelActor::spawn(KernelConfig::default());
    let kernel = actor.handle();
    kernel
        .open(
            "key-payload",
            OpenSource::Untitled(pm_kernel::synthetic::project(40)),
        )
        .wait()
        .unwrap()
        .unwrap();
    let published = kernel.published("key-payload").unwrap();
    let index = TimelineIndex::from_snapshot(&published.snapshot);
    let layer = pm_kernel::model::find_layer(published.snapshot.root().unwrap(), "L3").unwrap();
    let stored = pm_kernel::model::layer_at(published.snapshot.root().unwrap(), &layer)
        .unwrap()
        .get("p")
        .unwrap()
        .get("position.x")
        .unwrap()
        .get("kf")
        .unwrap()
        .at(0)
        .unwrap();
    let id = match stored.get("i").unwrap().kind() {
        pm_model::NodeKind::String(id) => id.as_str().unwrap(),
        _ => panic!("key id"),
    };
    let key = index.key(id).unwrap().2;
    match (key.stored.kind(), stored.kind()) {
        (pm_model::NodeKind::Object(indexed), pm_model::NodeKind::Object(source)) => {
            assert!(
                Arc::ptr_eq(indexed, source),
                "index copied the stored key payload"
            );
        }
        _ => panic!("stored key object"),
    }
    assert_eq!(key.stored.to_value(), stored.to_value());
    actor.shutdown();
}

#[test]
fn panel_and_painter_share_indexes_without_retaining_a_closed_document() {
    let actor = KernelActor::spawn(KernelConfig::default());
    let kernel = actor.handle();
    kernel
        .open(
            "shared-index",
            OpenSource::Untitled(pm_kernel::synthetic::project(40)),
        )
        .wait()
        .unwrap()
        .unwrap();
    let published = kernel.published("shared-index").unwrap();
    let mut panel = TimelineModel::default();
    let mut painter = TimelineModel::default();
    panel.sync(&published);
    painter.sync(&published);
    assert!(Arc::ptr_eq(&panel.index, &painter.index));
    let name = painter.index.layer("L3").unwrap().name.clone();
    let old = Arc::downgrade(&panel.index);
    let document = Arc::downgrade(&published.snapshot.document);
    drop(published);
    kernel
        .call_blocking(
            "shared-index",
            Request::new(
                Caller::native(),
                Call::Transact {
                    label: None,
                    body: WriteBody::Commands(vec![Command::SetLayerName {
                        layer_id: "L3".into(),
                        name: "Changed".into(),
                    }]),
                    expected_revision: None,
                },
            ),
        )
        .unwrap();
    let edited = kernel.published("shared-index").unwrap();
    panel.sync(&edited);
    assert!(!Arc::ptr_eq(&panel.index, &painter.index));
    assert_eq!(painter.index.layer("L3").unwrap().name, name);
    assert_eq!(
        panel.index.layer("L3").unwrap().name.as_str(),
        Some("Changed")
    );
    painter.sync(&edited);
    assert!(Arc::ptr_eq(&panel.index, &painter.index));
    assert!(old.upgrade().is_none());
    drop(edited);
    drop(panel);
    drop(painter);
    actor.shutdown();
    drop(kernel);
    assert!(document.upgrade().is_none());
}

fn same(a: &TimelineIndex, b: &TimelineIndex) {
    assert_eq!(a.layers.len(), b.layers.len());
    for (x, y) in a.layers.iter().zip(&b.layers) {
        assert_eq!(
            (
                &x.id,
                &x.name,
                x.visible,
                x.locked,
                x.effectively_locked,
                x.group.as_deref()
            ),
            (
                &y.id,
                &y.name,
                y.visible,
                y.locked,
                y.effectively_locked,
                y.group.as_deref()
            )
        );
        assert_eq!(x.channels.len(), y.channels.len());
        for (c, d) in x.channels.iter().zip(&y.channels) {
            assert_eq!(c.path, d.path);
            assert_eq!(c.value, d.value);
            let keys = |ch: &pm_panel_timeline::Channel| {
                ch.keys
                    .iter()
                    .map(|k| (k.id.clone(), k.time))
                    .collect::<Vec<_>>()
            };
            assert_eq!(keys(c), keys(d));
            for key in &c.keys {
                let (layer, channel, found) = a.key(&key.id).expect("key resolves");
                assert_eq!(
                    (layer.id.as_str(), channel.path.as_str()),
                    (x.id.as_str(), c.path.as_str())
                );
                assert_eq!(found.time, key.time);
                assert!(b.key(&key.id).is_some());
            }
            assert!(a.channel(&x.id, &c.path).is_some());
        }
    }
}

fn transact(kernel: &KernelHandle, commands: Vec<Command>) {
    let ack = kernel
        .call_blocking(
            "p",
            Request::new(
                Caller::native(),
                Call::Transact {
                    label: Some("edit".into()),
                    body: WriteBody::Commands(commands),
                    expected_revision: None,
                },
            ),
        )
        .unwrap();
    assert!(!matches!(ack.reply, Reply::Throw(_)), "{:?}", ack.reply);
}

#[test]
fn an_edit_reads_only_the_layers_it_touched() {
    std::thread::spawn(|| {
        let actor = KernelActor::spawn(KernelConfig::default());
        let kernel = actor.handle();
        kernel
            .open(
                "p",
                OpenSource::Untitled(pm_kernel::synthetic::project(400)),
            )
            .wait()
            .unwrap()
            .unwrap();
        let mut index = TimelineIndex::from_snapshot(&kernel.published("p").unwrap().snapshot);
        let edits: Vec<Vec<Command>> = vec![
            vec![PropertyCommand::Set(SetProperty::new("L57", "position.x", 5.0, 1.0)).into()],
            vec![
                KeyframeCommand::Add {
                    layer_id: "L130".into(),
                    channel: "rotation".into(),
                    time: 2.0,
                    key_id: "fresh".into(),
                    value: Some(pm_model::Value::Number(45.0)),
                }
                .into(),
            ],
            vec![Command::SetLayerName {
                layer_id: "L3".into(),
                name: "Renamed".into(),
            }],
            vec![Command::SetLayerVisible {
                layer_id: "L99".into(),
                visible: false,
            }],
            vec![Command::SetLayerLocked {
                layer_id: "L0".into(),
                locked: true,
            }],
        ];
        for edit in edits {
            transact(&kernel, edit);
            let snapshot = kernel.published("p").unwrap().snapshot.clone();
            let next = index.updated(&snapshot);
            same(&next, &TimelineIndex::from_snapshot(&snapshot));
            let shared = next
                .layers
                .iter()
                .zip(&index.layers)
                .filter(|(a, b)| Arc::ptr_eq(a, b))
                .count();
            assert!(
                shared >= next.layers.len() - 1,
                "{shared} of {}",
                next.layers.len()
            );
            index = next;
        }
        assert!(index.key("fresh").is_some());
        // Undo restores what a fresh read sees.
        for _ in 0..5 {
            kernel
                .call_blocking("p", Request::new(Caller::native(), HistoryCall::Undo))
                .unwrap();
            let snapshot = kernel.published("p").unwrap().snapshot.clone();
            let next = index.updated(&snapshot);
            same(&next, &TimelineIndex::from_snapshot(&snapshot));
            index = next;
        }
        assert!(index.key("fresh").is_none());
        actor.shutdown();
    })
    .join()
    .unwrap();
}

use pm_panel_timeline::render::Media;

struct Presenter(Media);
impl pm_panel_timeline::render::ModelPresenter for Presenter {
    fn accessibility_label(&self, row: &pm_panel_timeline::RowId) -> String {
        format!("{row:?}")
    }
    fn layer_label(&self, layer: &pm_panel_timeline::Layer) -> pm_panel_timeline::render::Label {
        pm_panel_timeline::render::Label::for_kind(&layer.kind)
    }
    fn media(&self, _: &pm_panel_timeline::Layer) -> pm_panel_timeline::render::Media {
        self.0
    }
    fn interpolation(
        &self,
        _: &pm_panel_timeline::Key,
    ) -> pm_panel_timeline::render::Interpolation {
        pm_panel_timeline::render::Interpolation::Linear
    }
}

#[test]
fn shared_rows_follow_media_selection_and_density_changes_on_the_same_model() {
    use pm_panel_timeline::{
        RowId,
        render::{RowContent, Scene},
        v4::row_id,
    };
    let store = DocumentStore::new_untitled(pm_kernel::synthetic::project(40));
    let mut model = TimelineModel::default();
    model.index = Arc::new(TimelineIndex::from_snapshot(&store.snapshot()));
    model.rebuild_rows();
    let mut tokens = pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default());
    let id = row_id(&RowId::Layer("L5".into()));
    let first = Scene::from_model(&model, &Presenter(Media::Ready), &tokens, 0.).unwrap();
    let second = Scene::from_model(&model.clone(), &Presenter(Media::Ready), &tokens, 0.).unwrap();
    let original = first.row(&id).unwrap();
    assert!(std::ptr::eq(original, second.row(&id).unwrap()));
    let offline = Scene::from_model(&model, &Presenter(Media::Offline), &tokens, 0.).unwrap();
    let RowContent::Layer {
        clip: Some(clip), ..
    } = &offline.row(&id).unwrap().content
    else {
        panic!("expected a clip");
    };
    assert_eq!(clip.media, Media::Offline);
    model.selection = Selection::from_parts(vec!["L5".into()], vec![], None);
    tokens.metrics.track_row += 4.;
    let selected = Scene::from_model(&model, &Presenter(Media::Ready), &tokens, 0.).unwrap();
    assert!(selected.row(&id).unwrap().selected);
    assert!(!original.selected);
    assert_eq!(selected.span(0).unwrap().2, tokens.metrics.track_row as f64);
    assert_eq!(selected.span(0).unwrap().2, first.span(0).unwrap().2 + 4.);
}

#[test]
fn adding_another_key_to_a_visible_row_keeps_layout_and_updates_marks() {
    use pm_panel_timeline::{
        RowId,
        render::{RowContent, Scene},
        v4::row_id,
    };
    let actor = KernelActor::spawn(KernelConfig::default());
    let kernel = actor.handle();
    kernel
        .open("p", OpenSource::Untitled(pm_kernel::synthetic::project(40)))
        .wait()
        .unwrap()
        .unwrap();
    let mut model = TimelineModel::default();
    model.sync(&kernel.published("p").unwrap());
    let tokens = pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default());
    let row = row_id(&RowId::Property {
        layer_id: "L5".into(),
        channel: "rotation".into(),
    });
    let mut first_layout = None;
    for i in 1..=2 {
        let key_id = format!("key-{i}");
        transact(
            &kernel,
            vec![
                KeyframeCommand::Add {
                    layer_id: "L5".into(),
                    channel: "rotation".into(),
                    time: i as f64 / 3.,
                    key_id: key_id.clone(),
                    value: Some(pm_model::Value::Number(5.)),
                }
                .into(),
            ],
        );
        model.sync(&kernel.published("p").unwrap());
        let scene = Scene::from_model(&model, &Presenter(Media::Ready), &tokens, 0.).unwrap();
        let RowContent::Property { keys, .. } = &scene.row(&row).unwrap().content else {
            panic!("expected rotation keys");
        };
        assert!(keys.iter().any(|key| key.id == key_id));
        assert_eq!(*first_layout.get_or_insert(model.rebuilds), model.rebuilds);
    }
    actor.shutdown();
}

#[test]
fn collapsed_rows_share_their_key_marks_even_when_a_key_is_selected_elsewhere() {
    use pm_panel_timeline::render::{RowContent, Scene};
    std::thread::spawn(|| {
        let actor = KernelActor::spawn(KernelConfig::default());
        let kernel = actor.handle();
        kernel
            .open(
                "p",
                OpenSource::Untitled(pm_kernel::synthetic::project(200)),
            )
            .wait()
            .unwrap()
            .unwrap();
        let tokens = pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default());
        let mut client =
            pm_panel_timeline::TimelineClient::new(kernel.clone(), "p", Caller::native()).unwrap();
        let summary = |scene: &Scene, layer: &str| {
            let row = scene.row(&pm_panel_timeline::v4::row_id(
                &pm_panel_timeline::RowId::Layer(layer.into()),
            ));
            match &row.expect("layer row").content {
                RowContent::Layer { summary, .. } => summary.clone(),
                _ => panic!("layer row"),
            }
        };
        let before =
            Scene::from_model(&client.model, &Presenter(Media::Ready), &tokens, 0.).unwrap();
        let key = client
            .model
            .index
            .layer("L5")
            .unwrap()
            .channels
            .iter()
            .find(|c| !c.keys.is_empty())
            .unwrap()
            .keys[0]
            .id
            .clone();
        kernel
            .call_blocking(
                "p",
                Request::new(Caller::native(), SelectionCall::Keys(vec![key.clone()])),
            )
            .unwrap();
        client.sync().unwrap();
        let after =
            Scene::from_model(&client.model, &Presenter(Media::Ready), &tokens, 0.).unwrap();
        let marks = summary(&after, "L5");
        assert!(marks.iter().any(|k| k.id == key));
        assert!(marks.iter().all(|k| !k.selected));
        assert!(Arc::ptr_eq(&summary(&before, "L5"), &marks));
        assert!(Arc::ptr_eq(&summary(&before, "L6"), &summary(&after, "L6")));
        actor.shutdown();
    })
    .join()
    .unwrap();
}

/// Key ids may repeat across layers: a key picked on the earlier layer is
/// selected on its property row and in the index, even when another layer
/// holds the same id.
#[test]
fn a_key_id_two_layers_share_is_selected_on_the_layer_it_was_picked_on() {
    use pm_panel_timeline::render::{RowContent, Scene};
    std::thread::spawn(|| {
        let actor = KernelActor::spawn(KernelConfig::default());
        let kernel = actor.handle();
        let layer = |id: &str| {
            format!(
                r#"{{"id":"{id}","name":"{id}","type":"shape","from":0,"dur":4,"on":true,"p":{{"opacity":{{"v":10,"kf":[{{"i":"k","t":1,"v":10}}],"expr":null}}}}}}"#
            )
        };
        let project = pm_model::json::parse(&format!(
            r#"{{"id":"P","compId":"C","name":"Shared ids","w":200,"h":100,"fps":30,"dur":10,"comps":{{}},"assets":{{}},"layers":[{},{}]}}"#,
            layer("first"),
            layer("second")
        ))
        .unwrap();
        kernel
            .open("p", OpenSource::Untitled(project))
            .wait()
            .unwrap()
            .unwrap();
        let tokens = pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default());
        let mut client =
            pm_panel_timeline::TimelineClient::new(kernel.clone(), "p", Caller::native()).unwrap();
        for call in client
            .model
            .select_keys("first", "opacity", &["k".into()], false, false)
            .unwrap()
        {
            kernel
                .call_blocking("p", Request::new(Caller::native(), call))
                .unwrap();
        }
        client.sync().unwrap();
        for id in ["first", "second"] {
            client.model.reveal_paths(id, &["opacity".into()]).unwrap();
        }
        let scene = Scene::from_model(&client.model, &Presenter(Media::Ready), &tokens, 0.).unwrap();
        let selected = |layer: &str| {
            let row = scene.row(&pm_panel_timeline::v4::row_id(
                &pm_panel_timeline::RowId::Property {
                    layer_id: layer.into(), channel: "opacity".into(),
                },
            ));
            match &row.expect("property row").content {
                RowContent::Property { keys, .. } => keys.iter().any(|k| k.selected),
                _ => panic!("property row"),
            }
        };
        assert!(selected("first"), "the picked layer shows its key selected");
        assert!(!selected("second"), "the other layer's key is not selected");
        let picked: Vec<_> = client
            .model
            .index
            .selected_keys(&client.model.selection)
            .into_iter()
            .map(|(l, _, k)| (l.id.clone(), k.id.clone()))
            .collect();
        assert_eq!(picked, [("first".to_owned(), "k".to_owned())]);
        assert_eq!(client.model.index.key_holders("k").len(), 2);
        actor.shutdown();
    })
    .join()
    .unwrap();
}

#[test]
fn independent_layer_nodes_with_equal_revisions_are_read_again() {
    let snapshot = |name| Snapshot {
        doc_id: 1,
        revision: 12,
        document: Arc::new(pm_model::Document::new(
            Some(
                pm_model::json::parse(&format!(
                    r#"{{"layers":[{{"id":"layer","name":"{name}"}}]}}"#
                ))
                .unwrap(),
            ),
            12,
        )),
        extension_bundle: Default::default(),
    };
    let before = TimelineIndex::from_snapshot(&snapshot("Before"));
    let after = before.updated(&snapshot("After"));
    assert_eq!(after.layer("layer").unwrap().name.as_str(), Some("After"));
}
