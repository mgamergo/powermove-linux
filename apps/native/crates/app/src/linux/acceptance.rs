//! The pinned keyboard harness submits GPUI input to the same window and
//! controller used at launch. Its cases check dispatch and document/UI state.
use crate::linux::{engine, project};
use crate::session::Controller;
use anyhow::{Context as _, Result, bail, ensure};
use gpui::{AsyncApp, Entity, Global, KeyDownEvent, Keystroke, PlatformInput, WindowHandle};
use pm_engine_service::{linux_audio::Audio, runtime::LinuxEngineHost};
use pm_kernel::session::SessionSource;
use pm_kernel::{Caller, KernelActor, KernelConfig, Request, SelectionCall};
use pm_shell::Command;
use serde_json::{Value, json};
use std::sync::Arc;
use std::{cell::RefCell, rc::Rc, time::Duration};

#[derive(Default)]
struct DispatchTrace {
    commands: RefCell<Vec<Command>>,
}
impl Global for DispatchTrace {}

pub(crate) fn record(command: &Command, cx: &gpui::App) {
    // A panel wake-up may interleave with a key press. It carries no key token.
    if command.name == "v4.platform" && command.token.is_none() {
        return;
    }
    if let Some(trace) = cx.try_global::<DispatchTrace>() {
        trace.commands.borrow_mut().push(command.clone());
    }
}

type Workspace = WindowHandle<pm_shell::view::Editor>;

pub(super) fn run() -> Result<()> {
    let cases: Vec<Value> = serde_json::from_reader(std::io::stdin().lock())?;
    let profile = tempfile::tempdir()?;
    let fonts = engine::Fonts::start()?;
    let actor = KernelActor::spawn(KernelConfig {
        journal_root: Some(profile.path().join("journals")),
        backup_root: Some(profile.path().join("backups")),
        lock_root: Some(profile.path().join("locks")),
        text: Some(fonts.kernel()),
        ..Default::default()
    });
    let audio = Audio::new()?;
    let engine = Arc::new(LinuxEngineHost::transport_with_audio(
        fonts.render(),
        audio.clone(),
    )?);
    let kernel = actor.handle();
    let directory = profile.path().to_owned();
    project::attachment(&kernel, &directory).wait()?;
    let mcp = crate::mcp::Host::new(kernel.clone(), directory.clone());
    let parts = super::WindowParts {
        kernel,
        engine: engine.clone(),
        gpu: Some(engine),
        profile: directory,
        electron: None,
        mcp,
        audio: Some(audio),
    };
    let out = Rc::new(RefCell::new(None));
    let report = out.clone();
    pm_shell::linux::run(move |cx| {
        cx.set_global(DispatchTrace::default());
        cx.set_gpu_requirements(Box::new(engine::preview_device_requirements()));
        let opened = super::open_controller_window(parts, None, None, cx).and_then(|handle| {
            let editor =
                super::editor(handle.window_id().as_u64(), cx).context("Missing editor")?;
            let window = handle
                .downcast::<pm_shell::view::Editor>()
                .context("Missing workspace")?;
            Ok((window, editor))
        });
        match opened {
            Ok((window, editor)) => {
                cx.spawn(async move |cx| {
                    let mut verdicts = serde_json::Map::new();
                    for case in cases {
                        let Some(id) = case["id"].as_str() else {
                            continue;
                        };
                        let result = if case["workflow"] == "group-split" {
                            group_split(window, &editor, cx).await
                        } else {
                            check(&case, window, &editor, cx).await
                        };
                        verdicts.insert(
                            id.into(),
                            json!(result.err().map(|error| error.to_string())),
                        );
                    }
                    *report.borrow_mut() = Some(Ok(Value::Object(verdicts)));
                    drop(editor);
                    let _ = window.update(cx, |_, window, _| window.remove_window());
                    cx.update(|cx| cx.quit());
                })
                .detach();
            }
            Err(error) => {
                *report.borrow_mut() = Some(Err(error));
                cx.quit();
            }
        }
    })?;
    actor.shutdown();
    let report = out
        .borrow_mut()
        .take()
        .context("Desktop closed before reporting")??;
    println!("{report}");
    Ok(())
}

#[derive(Debug, PartialEq)]
struct State {
    layers: Vec<(String, String)>,
    frame: i64,
    controls: bool,
    tool: String,
    revision: u64,
}

fn state(editor: &Controller, cx: &gpui::App) -> Option<State> {
    let published = editor.published.as_ref()?;
    let gizmos = editor.builtins.gizmos.as_ref()?.read(cx);
    let layers = pm_kernel::model::list_layers(
        published.snapshot.root()?,
        published.snapshot.open_comp().as_deref(),
    )
    .into_iter()
    .map(|layer| (layer.id, layer.kind))
    .collect();
    Some(State {
        layers,
        frame: (editor.time() * editor.rate.to_f64()).round() as i64,
        controls: gizmos.controls(),
        tool: editor.tool.clone(),
        revision: published.revision(),
    })
}

async fn wait(
    editor: &Entity<Controller>,
    cx: &mut AsyncApp,
    condition: impl Fn(&Controller, &gpui::App) -> bool,
) -> Result<()> {
    for _ in 0..600 {
        if cx.update(|cx| condition(editor.read(cx), cx)) {
            return Ok(());
        }
        cx.background_executor()
            .timer(Duration::from_millis(15))
            .await;
    }
    let message = cx.update(|cx| editor.read(cx).message.clone());
    bail!("Desktop controller did not settle: {message}");
}

async fn open_fixture(
    editor: &Entity<Controller>,
    fixture: pm_model::Value,
    selected: &str,
    seconds: f64,
    cx: &mut AsyncApp,
) -> Result<()> {
    cx.update(|cx| {
        editor.update(cx, |editor, cx| {
            if editor.session.is_some() {
                editor.compile_close()?;
            }
            editor.compile_open(
                &pm_kernel::new_id("fixture"),
                SessionSource::New(fixture),
                cx,
            )
        })
    })
    .map_err(anyhow::Error::msg)?;
    wait(editor, cx, |editor, _| {
        editor.viewer.is_some() && editor.builtins.gizmos.is_some()
    })
    .await?;
    let (kernel, project_id, document) = cx.update(|cx| {
        let editor = editor.read(cx);
        let published = editor
            .published
            .as_ref()
            .context("No project publication")?;
        Ok::<_, anyhow::Error>((
            editor.kernel.clone(),
            published.project.clone(),
            published.snapshot.doc_id,
        ))
    })?;
    kernel
        .call(
            &project_id,
            Request::new(
                Caller::native(),
                SelectionCall::Layers {
                    ids: vec![selected.into()],
                    add: false,
                },
            )
            .with_document(document),
        )
        .await
        .context("Selection service stopped")??;
    cx.update(|cx| {
        editor.update(cx, |editor, cx| {
            editor.refresh(cx);
            editor.seek(seconds);
        })
    });
    wait(editor, cx, |editor, _| {
        editor
            .published
            .as_ref()
            .is_some_and(|p| p.selection.layers() == [selected])
            && (editor.time() - seconds).abs() < 0.001
    })
    .await
}

fn add_layer(
    kind: &str,
    name: Option<String>,
    time: f64,
    duration: Option<f64>,
    content: pm_model::Map,
) -> (String, pm_kernel::Command) {
    use pm_kernel::{LayerCommand, commands::layers::AddLayer};
    let id = pm_kernel::new_id("L");
    let command = LayerCommand::Add(Box::new(AddLayer {
        id: id.clone(),
        layer_type: kind.into(),
        comp: None,
        name,
        from: None,
        duration,
        content,
        properties: pm_model::Map::new(),
        color: None,
        index: None,
        parent: None,
        blend: None,
        motion_blur: None,
        visible: None,
        shy: None,
        collapsed: None,
        track: None,
        time,
    }));
    (id, command.into())
}

fn prepare_command(
    window: Workspace,
    editor: &Entity<Controller>,
    name: &str,
    cx: &mut AsyncApp,
) -> Result<()> {
    let handled = gpui::AnyWindowHandle::from(window).update(cx, |_, window, cx| {
        use pm_shell::integration::Integration;
        crate::session::Bridge(editor.clone()).command(
            &Command {
                name: name.into(),
                args: Vec::new(),
                token: None,
            },
            window,
            cx,
        )
    })?;
    ensure!(handled, "Could not prepare {name}");
    Ok(())
}

async fn check(
    case: &Value,
    window: Workspace,
    editor: &Entity<Controller>,
    cx: &mut AsyncApp,
) -> Result<()> {
    let command = case["command"].as_str().context("No command")?;
    let chord = case["chord"].as_str().context("No chord")?;
    let args = case["args"].as_array().context("No arguments")?;
    let held = case["held"].as_bool().unwrap_or(false);
    let expected = !held || case["repeat"] == true;
    let mut project_json = project::new_project();
    let (_, pm_kernel::Command::Layer(pm_kernel::LayerCommand::Add(mut add))) = add_layer(
        "solid",
        Some("Fixture layer".into()),
        0.,
        Some(5.),
        Default::default(),
    ) else {
        unreachable!()
    };
    add.id = "fixture".into();
    // Give the kernel a regular document snapshot as the starting point.
    let mut store = pm_kernel::DocumentStore::new_untitled(project_json);
    store.transact(
        "Fixture",
        pm_kernel::Origin::Interface,
        &[pm_kernel::LayerCommand::Add(add).into()],
    )?;
    project_json = store.root().context("Missing fixture")?.to_value();
    open_fixture(editor, project_json, "fixture", 2., cx).await?;
    if matches!(command, "undo" | "redo") {
        prepare_command(window, editor, "newSolid", cx)?;
        wait(editor, cx, |editor, cx| {
            state(editor, cx).is_some_and(|s| s.layers.len() == 2)
        })
        .await?;
    }
    if command == "redo" {
        prepare_command(window, editor, "undo", cx)?;
        wait(editor, cx, |editor, cx| {
            state(editor, cx).is_some_and(|s| s.layers.len() == 1)
        })
        .await?;
    }
    if command == "toolSelect" {
        prepare_command(window, editor, "toolHand", cx)?;
    }
    let before = cx.update(|cx| {
        cx.global::<DispatchTrace>().commands.borrow_mut().clear();
        state(editor.read(cx), cx).unwrap()
    });
    dispatch(window, chord, held, cx)?;
    let changed = |state: &State| -> bool {
        match command {
            "newSolid" | "newShape" => {
                let kind = if command == "newSolid" {
                    "solid"
                } else {
                    "shape"
                };
                let new = state
                    .layers
                    .iter()
                    .filter(|(id, _)| id != "fixture")
                    .collect::<Vec<_>>();
                state.layers.len() == 2 && new.len() == 1 && new[0].1 == kind
            }
            "undo" | "delete" => state.layers.len() + 1 == before.layers.len(),
            "redo" | "split" => {
                state.layers.len() == before.layers.len() + 1
                    && state.layers.iter().all(|(_, kind)| kind == "solid")
            }
            "gotoStart" => state.frame == 0,
            "gotoEnd" => state.frame == 149,
            "prevFrame" => state.frame == before.frame - 1,
            "nextFrame" => state.frame == before.frame + 1,
            "stepFrames" => args
                .first()
                .and_then(Value::as_i64)
                .is_some_and(|by| state.frame == before.frame + by),
            "toggleLayerControls" => state.controls != before.controls,
            "toolSelect" | "toolAnchor" | "toolHand" | "toolRotate" | "toolZoom" => {
                state.tool == command
            }
            _ => false,
        }
    };
    if expected {
        if wait(editor, cx, |editor, cx| {
            state(editor, cx).is_some_and(|s| changed(&s))
        })
        .await
        .is_err()
        {
            let observed = cx.update(|cx| {
                format!(
                    "{:?}, receipts {:?}",
                    state(editor.read(cx), cx),
                    cx.global::<DispatchTrace>().commands.borrow()
                )
            });
            bail!("{command} did not produce its expected postcondition: {observed}");
        }
    } else {
        // A repeated key whose pinned binding ignores repeats must also leave
        // enough time for an accidentally queued native edit to publish.
        cx.background_executor()
            .timer(Duration::from_millis(160))
            .await;
    }
    cx.update(|cx| {
        let state = state(editor.read(cx), cx).context("No active fixture")?;
        let received = cx.global::<DispatchTrace>().commands.borrow();
        if expected {
            ensure!(changed(&state), "Unexpected native state: {state:?}");
            ensure!(
                received.len() == 1 && received[0].name == command && received[0].args == *args,
                "Expected exactly one {command} {args:?}, got {received:?}"
            );
            ensure!(
                received[0].token.is_some(),
                "The receipt did not originate at the keyboard"
            );
        } else {
            ensure!(
                state == before && received.is_empty(),
                "Held key changed state: {state:?}, {received:?}"
            );
        }
        Ok::<(), anyhow::Error>(())
    })
}

fn dispatch(window: Workspace, chord: &str, held: bool, cx: &mut AsyncApp) -> Result<()> {
    let mut keystroke = Keystroke::parse(&chord.replace('+', "-").replace("cmd-", "ctrl-"))
        .map_err(|error| anyhow::anyhow!("Invalid keystroke: {error:?}"))?;
    // The Linux platform uses Control for the shell's primary accelerator.
    keystroke.modifiers.platform = false;
    window.update(cx, |shell, window, cx| shell.focus_canvas(window, cx))?;
    gpui::AnyWindowHandle::from(window).update(cx, |_, window, cx| {
        window.dispatch_event(
            PlatformInput::KeyDown(KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: held,
                prefer_character_input: false,
            }),
            cx,
        );
        window.dispatch_event(PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }), cx);
    })?;
    Ok(())
}

async fn group_split(
    window: Workspace,
    editor: &Entity<Controller>,
    cx: &mut AsyncApp,
) -> Result<()> {
    let mut fixture = project::new_project();
    let root = fixture.as_object_mut().expect("fixture project object");
    for (key, number) in [("w", 640.), ("h", 360.), ("dur", 8.)] {
        root.insert(key, pm_model::Value::Number(number));
    }
    root.insert("name", pm_model::Value::from("Pro shortcut proof"));
    root.insert(
        "work",
        pm_model::Value::Array(vec![
            pm_model::Value::Number(0.),
            pm_model::Value::Number(8.),
        ]),
    );
    let mut commands = Vec::new();
    for (index, name) in ["Back", "Middle", "Front"].into_iter().enumerate() {
        let (_, pm_kernel::Command::Layer(pm_kernel::LayerCommand::Add(mut layer))) =
            add_layer("solid", Some(name.into()), 0., Some(8.), Default::default())
        else {
            unreachable!()
        };
        layer.id = name.into();
        layer.index = Some(index);
        layer.properties.insert(
            "position.x",
            pm_model::Value::Number(100. + index as f64 * 100.),
        );
        layer
            .properties
            .insert("position.y", pm_model::Value::Number(180.));
        commands.push(pm_kernel::LayerCommand::Add(layer).into());
    }
    commands.push(
        pm_kernel::GroupCommand::Group {
            layer_ids: vec!["Back".into(), "Middle".into()],
            group_id: "pair".into(),
            name: Some("Pair".into()),
            time: 4.,
        }
        .into(),
    );
    let mut store = pm_kernel::DocumentStore::new_untitled(fixture);
    store.transact("Fixture", pm_kernel::Origin::Interface, &commands)?;
    let fixture = store.root().context("Fixture failed to open")?.to_value();
    open_fixture(editor, fixture, "pair", 4., cx).await?;
    wait(editor, cx, |editor, _| {
        editor
            .viewer
            .as_ref()
            .is_some_and(|v| v.status().presented > 0)
    })
    .await?;
    cx.update(|cx| cx.global::<DispatchTrace>().commands.borrow_mut().clear());
    dispatch(window, "cmd+shift+d", false, cx)?;
    wait(editor, cx, |editor, _| {
        editor
            .published
            .as_ref()
            .is_some_and(|p| p.history.applied == 1)
    })
    .await?;
    cx.update(|cx| {
        let editor = editor.read(cx);
        let p = editor
            .published
            .as_ref()
            .context("No active group fixture")?;
        let layers =
            pm_kernel::model::list_layers(p.snapshot.root().context("Fixture lost root")?, None);
        let groups: Vec<_> = layers
            .iter()
            .filter(|layer| layer.kind == "group")
            .collect();
        let members: Vec<_> = groups
            .iter()
            .map(|group| {
                layers
                    .iter()
                    .filter(|layer| layer.group.as_deref() == Some(group.id.as_str()))
                    .count()
            })
            .collect();
        ensure!(
            groups.len() == 2 && members == [2, 2],
            "Expected two groups with two members apiece, got {members:?}"
        );
        let selected = p
            .selection
            .layers()
            .first()
            .context("No layer selected after split")?;
        ensure!(
            groups.iter().any(|layer| &layer.id == selected),
            "Selection is not a group"
        );
        ensure!(
            p.history.entries == 1 && p.history.undo_label.as_deref() == Some("Split"),
            "Unexpected history: {:?}",
            p.history
        );
        let trace = cx.global::<DispatchTrace>();
        let receipts = trace.commands.borrow();
        ensure!(
            receipts.len() == 1
                && receipts[0].name == "split"
                && receipts[0].args.is_empty()
                && receipts[0].token.is_some(),
            "Incorrect split receipt: {receipts:?}"
        );
        let log = editor.errors.borrow();
        let errors = &log.entries;
        ensure!(
            p.fault.is_none() && errors.is_empty(),
            "Editor reported errors: {:?}, {errors:?}",
            p.fault
        );
        Ok(())
    })
}
