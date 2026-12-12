//! Native shortcut and chooser routes for the vector inspector and timeline.
use crate::session::Controller;
use gpui::{Context, Window};
use pm_kernel::commands::vector::{PathEdit, VectorCommand};
use pm_kernel::{Call, WriteBody};
use pm_panel_timeline::vector::PathKeyTarget;
use serde_json::{Value, json};

impl Controller {
    pub(crate) fn paste_shape_as_morph(
        &mut self,
        layers: &[pm_model::Value],
        cx: &mut Context<Self>,
    ) -> bool {
        let [layer] = layers else { return false };
        if layer.get("type").and_then(pm_model::Value::as_str) != Some("shape") {
            return false;
        }
        let Some(target) = self
            .builtins
            .timeline
            .as_ref()
            .and_then(|view| view.read(cx).selected_morph_key())
        else {
            return false;
        };
        let Some(published) = self.published.clone() else {
            return false;
        };
        let layer = layer.clone();
        let document = published.snapshot.doc_id;
        let time = self.time();
        cx.spawn(async move |owner, cx| {
            let copied = cx
                .background_executor()
                .spawn(async move {
                    copied_geometry(&published, &target, layer, time)
                        .map(|geometry| (target, geometry))
                })
                .await;
            let _ = owner.update(cx, |controller, cx| match copied {
                Ok((target, geometry)) => controller.commit_morph_target(
                    document,
                    &target,
                    PathEdit::SetMorphGeometry { geometry },
                    cx,
                ),
                Err(error) => controller.note(error, cx),
            });
        })
        .detach();
        true
    }

    pub(crate) fn panel_vector_command(
        &mut self,
        name: &str,
        args: &[Value],
        shortcut: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let inspector = self.builtins.views.get("inspector").cloned();
        let timeline = self.builtins.timeline.clone();
        let inspector_focused = inspector
            .as_ref()
            .is_some_and(|view| view.read(cx).focused_node(window).is_some());
        let timeline_focused = timeline
            .as_ref()
            .is_some_and(|view| view.read(cx).keyboard_focused());
        match name {
            "vector.seek" if !shortcut => {
                let Some(time) = args.first().and_then(Value::as_f64) else {
                    return false;
                };
                self.seek(time);
                true
            }
            "vector.panelKeyPath"
                if !self.home_visible && (inspector_focused || timeline_focused) =>
            {
                if inspector_focused {
                    inspector.is_some_and(|view| {
                        view.update(cx, |view, cx| view.key_vector_point_path(window, cx))
                    })
                } else {
                    timeline
                        .is_some_and(|view| view.update(cx, |view, cx| view.key_focused_path(cx)))
                }
            }
            "vector.addAnimator"
                if !self.home_visible && (inspector_focused || timeline_focused) =>
            {
                inspector.is_some_and(|view| {
                    view.update(cx, |view, cx| {
                        view.activate_panel_control("vector:add-animator", window, cx)
                    })
                })
            }
            "vector.morphMenu"
                if !self.home_visible && (!shortcut || timeline_focused || inspector_focused) =>
            {
                let Some(target) = timeline
                    .as_ref()
                    .and_then(|view| view.read(cx).selected_morph_key())
                else {
                    return false;
                };
                if args
                    .first()
                    .and_then(Value::as_str)
                    .is_some_and(|path| path != target.path)
                {
                    return false;
                }
                self.pick_vector_morph(target, window, cx)
            }
            _ => false,
        }
    }

    fn pick_vector_morph(
        &mut self,
        target: PathKeyTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(published) = self.published.as_ref() else {
            return false;
        };
        let Some(root) = published.snapshot.root() else {
            return false;
        };
        let Some(location) = pm_kernel::model::find_layer(root, &target.layer) else {
            return false;
        };
        let mut items = vec![json!({"header":true,"label":"Morph to shape"})];
        items.extend(
            pm_kernel::model::list_layers(root, location.comp_id.as_deref())
                .into_iter()
                .filter(|layer| layer.kind == "shape" && layer.id != target.layer)
                .map(|layer| json!({"id":layer.id,"label":layer.name})),
        );
        items.push(json!({"separator":true}));
        items.push(json!({"label":"Choose SVG File…", "svg":true}));
        let document = published.snapshot.doc_id;
        let options = items.clone();
        let owner = cx.entity().downgrade();
        crate::v4_native::menu(window, &items, cx, move |index, cx| {
            let Some(item) = index.and_then(|index| crate::v4_native::menu_item(&options, index))
            else {
                return;
            };
            let _ = owner.update(cx, |controller, cx| {
                if item["svg"] == true {
                    controller.pick_svg_morph(document, target.clone(), cx);
                } else if let Some(source) = item["id"].as_str() {
                    controller.commit_morph_target(
                        document,
                        &target,
                        PathEdit::SetMorphTarget {
                            source_layer_id: source.to_owned(),
                            source_path_id: None,
                        },
                        cx,
                    );
                }
            });
        });
        true
    }

    fn pick_svg_morph(&mut self, document: u64, target: PathKeyTarget, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        let picked = crate::platform::choose_paths(
            &self.host.borrow().window,
            false,
            false,
            &["svg"],
            "Use as Morph Target",
        );
        #[cfg(target_os = "linux")]
        let picked = {
            use crate::platform::PlatformIo;
            let owner = crate::seams::window::WindowRef::new(self.shell_window_id(cx));
            crate::platform::linux::io(cx).pick(&owner, crate::platform::PickKind::Files {
                extensions: vec!["svg".into()], multiple: false, folders: false,
            })
        };
        cx.spawn(async move |owner, cx| {
            #[cfg(target_os = "linux")]
            let Ok(Ok(Some(paths))) = picked.recv().await else { return };
            #[cfg(target_os = "linux")]
            let Some(path) = paths.into_iter().next() else { return };
            #[cfg(target_os = "macos")]
            let Some(path) = picked
                .recv()
                .await
                .ok()
                .and_then(|paths| paths.into_iter().next())
            else {
                return;
            };
            let geometry = cx
                .background_executor()
                .spawn(async move { pm_builtins::svg_import::morph_geometry(&path) })
                .await;
            let _ = owner.update(cx, |controller, cx| match geometry {
                Ok(geometry) => controller.commit_morph_target(
                    document,
                    &target,
                    PathEdit::SetMorphGeometry { geometry },
                    cx,
                ),
                Err(error) => controller.note(error, cx),
            });
        })
        .detach();
    }

    pub(crate) fn commit_morph_target(
        &mut self,
        document: u64,
        target: &PathKeyTarget,
        edit: PathEdit,
        cx: &mut Context<Self>,
    ) {
        let Some(published) = self
            .published
            .as_ref()
            .filter(|p| p.snapshot.doc_id == document)
        else {
            return;
        };
        let row = pm_panel_timeline::RowId::Property {
            layer_id: target.layer.clone(),
            channel: target.channel.clone(),
        };
        let valid = self.builtins.timeline.as_ref().is_some_and(|timeline| {
            timeline
                .read(cx)
                .model()
                .path_key_target(&row, &target.key)
                .as_ref()
                == Some(target)
        });
        if !valid {
            self.note(
                "The Path key changed. Select it again to set a morph target.".into(),
                cx,
            );
            return;
        }
        self.call(
            Call::Transact {
                label: None,
                expected_revision: Some(published.revision()),
                body: WriteBody::Commands(vec![
                    VectorCommand::EditPath {
                        layer_id: target.layer.clone(),
                        path_id: target.path.clone(),
                        time: target.time,
                        edit,
                    }
                    .into(),
                ]),
            },
            cx,
        );
    }
}

fn copied_geometry(
    published: &pm_kernel::Published,
    target: &PathKeyTarget,
    layer: pm_model::Value,
    time: f64,
) -> Result<pm_model::schema::PathGeometry, String> {
    use pm_eval::{Comp, Evaluator, Scope, node};
    use pm_model::schema::PathGeometry;
    let root = published.snapshot.root().ok_or("Open a composition")?;
    let open = pm_kernel::model::render_comp_id(root).ok_or("Open a composition")?;
    let loc = pm_kernel::model::find_layer(root, &target.layer).ok_or("Path layer was removed")?;
    let comp = Comp::in_root(root, loc.comp_id.as_deref().unwrap_or(&open), 0)
        .map_err(|e| e.to_string())?;
    let project = Comp::in_root(root, &open, 0).map_err(|e| e.to_string())?;
    let layer = pm_model::Node::from_value(layer, 0);
    let mut evaluator = Evaluator::new();
    let mut scope = Scope::new(&mut evaluator, &comp, &project);
    let paths = node::array(node::member(layer.get("d"), "paths")).unwrap_or_default();
    let mut geometry = if paths.is_empty() {
        scope
            .parametric_path_geometry(&layer, time)
            .map_err(|e| e.message)?
            .ok_or("The copied shape has no editable outline")?
    } else {
        let (_, matrices, _) = scope.path_geometry(&layer, time).map_err(|e| e.message)?;
        let mut contours = Vec::new();
        for (path, [a, b, c, d, tx, ty]) in paths.iter().zip(matrices) {
            let Some(id) = node::string(path.get("id")).and_then(pm_model::JsString::as_str) else {
                continue;
            };
            let shape = scope
                .editable_path(&layer, path, time, &format!("g.{id}"))
                .map_err(|e| e.message)?;
            let transform = |x: f64, y: f64| [a * x + c * y, b * x + d * y];
            for mut contour in shape.contours.into_iter().flatten() {
                for point in contour.points.iter_mut().flatten() {
                    let [x, y] =
                        transform(point.x.unwrap_or_default(), point.y.unwrap_or_default());
                    let [ix, iy] = transform(
                        point.in_x.unwrap_or_default(),
                        point.in_y.unwrap_or_default(),
                    );
                    let [ox, oy] = transform(
                        point.out_x.unwrap_or_default(),
                        point.out_y.unwrap_or_default(),
                    );
                    point.x = Some(x + tx);
                    point.y = Some(y + ty);
                    point.in_x = Some(ix);
                    point.in_y = Some(iy);
                    point.out_x = Some(ox);
                    point.out_y = Some(oy);
                }
                contours.push(contour);
            }
        }
        PathGeometry {
            contours: Some(contours),
            ..Default::default()
        }
    };
    geometry.name = node::string(layer.get("name")).cloned();
    Ok(geometry)
}
