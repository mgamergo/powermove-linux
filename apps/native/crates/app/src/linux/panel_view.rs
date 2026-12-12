//! GPUI adapter for accepted V4 publications. The panel worker owns the
//! authored tree and validates input against the generation and revision drawn.
use super::panel_input::{Edit, Field};
use crate::{
    colour_model::Color,
    colour_picker::{self, Picker},
    v4_compile::{Kit, Prepared, TokenTable},
};
use gpui::{prelude::*, *};
use pm_builtins::{Builtins, Publication};
use pm_design::Tokens;
use pm_shell::{control_gpui::GpuiControl, ease, grade};
use pm_surface::{
    Id,
    events::{DragData, DragEffect, EventDetail},
    kit::Component,
};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    collections::{BTreeMap, HashMap, VecDeque},
    sync::Arc,
};

pub(crate) struct PanelView {
    runtime: Arc<Builtins>,
    publication: Publication,
    table: TokenTable,
    prepared: Prepared,
    scrolls: HashMap<Id, ScrollHandle>,
    controls: HashMap<Id, ControlSlot>,
    colour: Option<(Id, ColourSlot)>,
    colour_anchors: std::rc::Rc<std::cell::RefCell<HashMap<Id, Bounds<Pixels>>>>,
    window: Option<AnyWindowHandle>,
    scrub_ops: VecDeque<ScrubOp>,
    scrub_gesture: Option<u64>,
    scrub_owner: Option<ScrubOwner>,
    scrub_busy: bool,
    colour_kernel_open: bool,
    colour_listener_tickets: usize,
    fields: HashMap<Id, FieldSlot>,
    split_header: bool,
    inspector_scroll: ScrollHandle,
    dragging: Option<Id>,
    grade_drawn: std::rc::Rc<std::cell::RefCell<HashMap<Id, Bounds<Pixels>>>>,
    grade_motion: GradeMotion,
    ease_pending: EaseCurves,
    ease_seen: EaseCurves,
    grade_drag: Option<GradeDragState>,
    #[cfg(test)]
    events: Vec<(Id, SharedString, Value)>,
}

struct ControlSlot {
    control: Entity<GpuiControl>,
    kind: pm_shell::control::Kind,
    binding: Option<SharedString>,
    semantic: Option<SharedString>,
    _events: Subscription,
}

struct FieldSlot {
    field: Entity<Field>,
    binding: Option<SharedString>,
    semantic: Option<SharedString>,
    _events: Subscription,
    _blur: Subscription,
    gesture_open: bool,
}

struct ColourSlot {
    picker: Entity<Picker>,
    target: ColourTarget,
    _events: Subscription,
}

#[derive(Clone)]
struct ColourTarget {
    generation: u64,
    revision: u64,
    semantic: Option<SharedString>,
    binding: Option<SharedString>,
    disabled: bool,
    listener: bool,
    initial: Value,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScrubOwner {
    Colour,
    Number,
}

enum ScrubOp {
    Begin(Option<String>, ScrubOwner),
    Value(SharedString, Value),
    Finish(bool),
}

type GradeMotion = std::rc::Rc<
    std::cell::RefCell<HashMap<Id, (pm_design::motion::Animated<2>, std::time::Instant)>>,
>;
type EaseCurves = std::rc::Rc<std::cell::RefCell<HashMap<Id, ([f64; 4], std::time::Instant)>>>;
const EASE_PREVIEW: f32 = 1.2;

#[derive(Clone)]
struct GradeDragState {
    id: Id,
    binding: Option<SharedString>,
    start: Point<Pixels>,
    active: bool,
    original: Kit,
    kind: GradeDrag,
}

#[derive(Clone)]
enum GradeDrag {
    Wheel {
        from: (f64, f64),
        reach: f32,
        keep: [f64; 3],
        neutral: f64,
        range: [f64; 2],
        live: [f64; 3],
    },
    Master {
        from: f64,
        travel: f32,
        range: [f64; 2],
        neutral: f64,
        live: f64,
    },
    Curve {
        graph: grade::Graph,
        rest: Vec<f64>,
        original: grade::Curve,
        point: usize,
        from: (f64, f64),
        at: Point<Pixels>,
        live: grade::Curve,
        leaving: bool,
    },
    Pad {
        min: [f64; 2],
        max: [f64; 2],
        live: [f64; 2],
    },
    Ramp {
        range: [f64; 2],
        live: f64,
    },
    Ease {
        graph: ease::Graph,
        knob: usize,
        from: (f64, f64),
        at: Point<Pixels>,
        original: [f64; 4],
        live: [f64; 4],
    },
}

fn queued_colour_begin(ops: &VecDeque<ScrubOp>) -> bool {
    ops.iter()
        .any(|op| matches!(op, ScrubOp::Begin(_, ScrubOwner::Colour)))
}

fn grade_inside(bounds: Bounds<Pixels>, inset: f32) -> Bounds<Pixels> {
    let inset = px(inset);
    Bounds::new(
        bounds.origin + point(inset, inset),
        gpui::size(
            (bounds.size.width - inset * 2.).max(px(1.)),
            (bounds.size.height - inset * 2.).max(px(1.)),
        ),
    )
}

fn curve_graph(bounds: Bounds<Pixels>, tokens: &pm_design::Tokens) -> grade::Graph {
    grade::Graph::new(grade_inside(bounds, grade::curve_inset(tokens)))
}

fn ease_graph(
    bounds: Bounds<Pixels>,
    range: (f64, f64),
    tokens: &pm_design::Tokens,
) -> ease::Graph {
    let inset = tokens.metrics.keyframe / 2. + tokens.metrics.border;
    ease::Graph::new(grade_inside(bounds, inset), range)
}

fn grade_side(kit: &Kit, width: f32, tokens: &pm_design::Tokens) -> f32 {
    let metrics = &tokens.metrics;
    match kit {
        Kit::Curve { .. } => width.clamp(metrics.curve_editor, metrics.curve_editor_max),
        Kit::Ease { .. } => metrics.curve_editor,
        Kit::Pad { .. } => 2. * metrics.control,
        Kit::Ramp { .. } => metrics.control,
        _ => width.clamp(metrics.grade_wheel, metrics.grade_wheel_max),
    }
}

fn unit_in(bounds: Bounds<Pixels>, at: Point<Pixels>) -> (f64, f64) {
    let along = |position: Pixels, from: Pixels, span: Pixels| {
        let span = f32::from(span);
        if span > 0. {
            (f32::from(position - from) / span).clamp(0., 1.) as f64
        } else {
            0.5
        }
    };
    (
        along(at.x, bounds.left(), bounds.size.width),
        along(at.y, bounds.top(), bounds.size.height),
    )
}

fn precise(value: f64) -> f64 {
    (value * 1000.).round() / 1000.
}

fn settle_wheel(
    motion: &GradeMotion,
    id: Id,
    target: (f64, f64),
    dragged: bool,
    tokens: &pm_design::Tokens,
    window: &mut Window,
) -> (f64, f64) {
    use pm_design::motion::{Animated, POINT_PRECISION, Preset};
    let goal = [target.0 as f32, target.1 as f32];
    let now = std::time::Instant::now();
    let mut all = motion.borrow_mut();
    let (spring, last) = all.entry(id).or_insert_with(|| {
        (
            Animated::new(
                goal,
                Preset::Layout.spring(&tokens.motion),
                POINT_PRECISION / 100.,
            ),
            now,
        )
    });
    if dragged || tokens.accessibility.reduce_motion {
        spring.snap(goal);
    } else if spring.target != goal {
        spring.animate_to(goal, Preset::Layout.spring(&tokens.motion));
    }
    let dt = now.duration_since(*last).as_secs_f32();
    *last = now;
    if spring.step(dt) {
        window.request_animation_frame();
    }
    (spring.value[0] as f64, spring.value[1] as f64)
}

fn ramp_value(unit: f64, range: [f64; 2]) -> f64 {
    ((range[0] + unit.clamp(0., 1.) * (range[1] - range[0])) * 100.).round() / 100.
}

fn place_curve_point(curve: &grade::Curve, point: usize, x: f64) -> f64 {
    let mut order: Vec<usize> = (0..curve.points.len()).collect();
    order.sort_by(|a, b| {
        curve.points[*a]
            .0
            .total_cmp(&curve.points[*b].0)
            .then(a.cmp(b))
    });
    let at = order.iter().position(|index| *index == point).unwrap_or(0);
    let low = at
        .checked_sub(1)
        .map_or(0., |index| curve.points[order[index]].0 + 0.001);
    let high = order
        .get(at + 1)
        .map_or(1., |index| curve.points[*index].0 - 0.001);
    if high < low {
        return curve.points[point].0;
    }
    precise(x.clamp(low.max(0.), high.min(1.)))
}

impl PanelView {
    pub fn new(
        runtime: Arc<Builtins>,
        publication: Publication,
        tokens: Tokens,
        split_header: bool,
    ) -> Self {
        let table = TokenTable::new(tokens);
        let prepared = Prepared::new(publication.surface.clone(), &table);
        Self {
            runtime,
            publication,
            table,
            prepared,
            scrolls: HashMap::new(),
            controls: HashMap::new(),
            colour: None,
            colour_anchors: Default::default(),
            window: None,
            scrub_ops: VecDeque::new(),
            scrub_gesture: None,
            scrub_owner: None,
            scrub_busy: false,
            colour_kernel_open: false,
            colour_listener_tickets: 0,
            fields: HashMap::new(),
            split_header,
            inspector_scroll: ScrollHandle::new(),
            dragging: None,
            grade_drawn: Default::default(),
            grade_motion: Default::default(),
            ease_pending: Default::default(),
            ease_seen: Default::default(),
            grade_drag: None,
            #[cfg(test)]
            events: vec![],
        }
    }

    pub fn install(&mut self, publication: Publication, cx: &mut Context<Self>) {
        if self.publication.generation != publication.generation {
            self.scrolls.clear();
            self.controls.clear();
            if let Some((_, slot)) = &self.colour {
                slot.picker
                    .update(cx, |picker, cx| picker.finish_invalidated(true, cx));
            }
            self.fields.clear();
            self.dragging = None;
            self.inspector_scroll = ScrollHandle::new();
        }
        self.prepared = Prepared::new(publication.surface.clone(), &self.table);
        self.fields
            .retain(|id, _| self.prepared.node(*id).is_some());
        self.scrolls
            .retain(|id, _| self.prepared.node(*id).is_some());
        self.controls
            .retain(|id, _| self.prepared.node(*id).is_some());
        self.colour_anchors
            .borrow_mut()
            .retain(|id, _| self.prepared.node(*id).is_some());
        self.publication = publication;
        self.revalidate_colour(cx);
        cx.notify();
    }

    fn header_title(&self, header: Id) -> Option<Id> {
        let words = |node: &crate::v4_compile::NodeView| {
            node.text.is_some()
                || (!node.children.is_empty()
                    && node
                        .children
                        .iter()
                        .all(|child| self.prepared.node(*child).is_some_and(|n| n.is_plain_text)))
        };
        let node = self.prepared.node(header)?;
        if node.component.is_none() && words(node) {
            return Some(header);
        }
        node.children.iter().copied().find(|child| {
            self.prepared
                .node(*child)
                .is_some_and(|n| n.component.is_none() && words(n))
        })
    }

    pub fn header(
        &mut self,
        tabbed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let id = self.prepared.header?;
        let title = tabbed.then(|| self.header_title(id)).flatten();
        Some(self.element(id, title, window, cx))
    }

    /// The v4 control change contract: a listener receives `change`; a
    /// bound control without one writes its value to the model lease.
    fn change(&mut self, id: Id, value: Value, cx: &mut Context<Self>) {
        let Some(raw) = self.publication.surface.node(id) else {
            return;
        };
        if raw.listeners.contains_key("change") {
            self.send(
                id,
                "change",
                EventDetail {
                    value: Some(value),
                    ..Default::default()
                },
                cx,
            );
        } else if let Some(binding) = self
            .prepared
            .node(id)
            .and_then(|node| node.binding.clone().filter(|_| !node.local_change))
        {
            let ticket = self.runtime.write(&self.publication.panel, &binding, value);
            if let Ok(ticket) = ticket {
                cx.spawn(async move |_, _| {
                    let _ = ticket.await;
                })
                .detach();
            }
        }
    }

    /// A v4 pop-up, toggle or colour well hosted by the shared GPUI control
    /// vocabulary. The handle/entity owns control behavior; this view owns
    /// only translation back into surface events and model leases.
    fn hosted_control(
        &mut self,
        node: &crate::v4_compile::NodeView,
        raw: &pm_surface::Node,
        kind: pm_shell::control::Kind,
        cx: &mut Context<Self>,
    ) -> Entity<GpuiControl> {
        let id = node.id;
        if self.controls.get(&id).is_some_and(|slot| {
            slot.kind != kind || slot.binding != node.binding || slot.semantic != node.semantic
        }) {
            self.controls.remove(&id);
        }
        let value = raw.props.get("value").cloned().unwrap_or(Value::Null);
        let options = crate::v4_control::control_options(kind, raw);
        if let Some(slot) = self.controls.get(&id) {
            let control = slot.control.clone();
            control.update(cx, |control, cx| {
                control.set_value(value, options, cx);
                control.set_enabled(!node.disabled, cx);
            });
            return control;
        }

        let label = raw.props.get("label").and_then(Value::as_str).unwrap_or("");
        let identifier = format!(
            "v4.{}.{}",
            self.publication.panel,
            raw.props.get("id").and_then(Value::as_str).unwrap_or(label)
        );
        let tokens = self.table.tokens.clone();
        let control = cx.new(|cx| {
            let spec = pm_shell::control::ControlSpec {
                kind,
                label,
                identifier: &identifier,
                value: &value,
                options,
                disabled: node.disabled,
                default: false,
                destructive: false,
                inline: matches!(
                    crate::v4_compile::variant(raw),
                    Some("inline" | "quiet" | "pulldown")
                ) && matches!(kind, pm_shell::control::Kind::Popup),
                quiet: crate::v4_compile::variant(raw) == Some("quiet"),
                pull: crate::v4_compile::variant(raw) == Some("pulldown"),
                tint: None,
                symbol: None,
                glass: false,
                well: node.well,
            };
            GpuiControl::new(
                crate::seams::control::LinuxControl::new(spec, &tokens).into_handle(),
                cx,
            )
        });
        let events = cx.subscribe(&control, move |view, _, value, cx| {
            if matches!(kind, pm_shell::control::Kind::Well) {
                if view.colour.is_none() {
                    view.open_colour_deferred(id, cx);
                }
            } else {
                view.change(id, value.clone(), cx);
            }
        });
        self.controls.insert(
            id,
            ControlSlot {
                control: control.clone(),
                kind,
                binding: node.binding.clone(),
                semantic: node.semantic.clone(),
                _events: events,
            },
        );
        control
    }

    fn editable(
        &mut self,
        node: &crate::v4_compile::NodeView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<Field>> {
        let id = node.id;
        let raw = self.publication.surface.node(id)?;
        if raw.r#type != "input"
            || matches!(node.kit, Kit::Secure)
            || (node.number.is_none() && raw.input.is_none())
            || !["input", "change", "keydown"]
                .iter()
                .any(|key| raw.listeners.contains_key(*key))
                && node.binding.is_none()
        {
            return None;
        }
        let text = node
            .number
            .map(|facts| facts.text(facts.value))
            .or_else(|| raw.input.as_ref().map(|input| input.displayed.clone()))
            .unwrap_or_default();
        let placeholder = raw
            .props
            .get("metadata")
            .and_then(|m| m["placeholder"].as_str())
            .unwrap_or_default()
            .to_owned();
        if self
            .fields
            .get(&id)
            .is_some_and(|slot| slot.binding != node.binding || slot.semantic != node.semantic)
        {
            self.fields.remove(&id);
        }
        if let Some(slot) = self.fields.get(&id) {
            slot.field.update(cx, |field, _| {
                field.sync(text, field.focus.is_focused(window));
                field.placeholder = placeholder;
                field.disabled = node.disabled;
                field.number = node.number.map(Into::into);
            });
            return Some(slot.field.clone());
        }
        let mut blur = None;
        let field = cx.new(|cx| {
            let mut field = Field::new(text, self.table.tokens.clone(), cx);
            field.placeholder = placeholder;
            field.disabled = node.disabled;
            field.number = node.number.map(Into::into);
            blur = Some(cx.on_blur(&field.focus, window, |field, _, cx| field.commit(cx)));
            field
        });
        let events = cx.subscribe(&field, move |view, source, edit, cx| {
            if view
                .fields
                .get(&id)
                .is_some_and(|slot| slot.field == source)
            {
                view.field_event(id, edit, cx);
            }
        });
        self.fields.insert(
            id,
            FieldSlot {
                field: field.clone(),
                binding: node.binding.clone(),
                semantic: node.semantic.clone(),
                _events: events,
                _blur: blur.expect("created with field"),
                gesture_open: false,
            },
        );
        Some(field)
    }

    fn field_event(&mut self, id: Id, edit: &Edit, cx: &mut Context<Self>) {
        let Some(raw) = self.publication.surface.node(id) else {
            return;
        };
        let Some(node) = self.prepared.node(id) else {
            return;
        };
        if node.disabled {
            return;
        }
        match edit {
            Edit::Input(text) if raw.listeners.contains_key("input") => {
                self.send(
                    id,
                    "input",
                    EventDetail {
                        value: Some(json!(text)),
                        ..Default::default()
                    },
                    cx,
                );
            }
            Edit::Scrub(value) | Edit::FinishScrub(value) => {
                let finish = matches!(edit, Edit::FinishScrub(_));
                if let Some(binding) = node.binding.clone().filter(|_| !node.local_change) {
                    let Some(slot) = self.fields.get_mut(&id) else {
                        return;
                    };
                    if !slot.gesture_open {
                        slot.gesture_open = true;
                        self.scrub_ops
                            .push_back(ScrubOp::Begin(None, ScrubOwner::Number));
                    }
                    self.scrub_ops
                        .push_back(ScrubOp::Value(binding, json!(value)));
                    if finish {
                        slot.gesture_open = false;
                        self.scrub_ops.push_back(ScrubOp::Finish(true));
                    }
                    self.scrub_pump(cx);
                } else if finish {
                    self.send(
                        id,
                        "change",
                        EventDetail {
                            value: Some(json!(value)),
                            ..Default::default()
                        },
                        cx,
                    );
                } else if node.commit_on_release
                    && let Some(number) = node.number
                {
                    self.send(
                        id,
                        "input",
                        EventDetail {
                            value: Some(json!(number.text(*value))),
                            ..Default::default()
                        },
                        cx,
                    );
                }
            }
            Edit::Commit(text) => {
                let value = if let Some(number) = node.number {
                    let Ok(value) = text.parse::<f64>() else {
                        return;
                    };
                    if !value.is_finite() {
                        return;
                    }
                    json!(value.max(number.min).min(number.max))
                } else {
                    json!(text)
                };
                if raw.listeners.contains_key("change") {
                    self.send(
                        id,
                        "change",
                        EventDetail {
                            value: Some(value),
                            ..Default::default()
                        },
                        cx,
                    );
                } else if let Some(binding) = node.binding.as_deref()
                    && let Ok(ticket) = self.runtime.write(&self.publication.panel, binding, value)
                {
                    cx.spawn(async move |_, _| {
                        let _ = ticket.await;
                    })
                    .detach();
                }
            }
            Edit::Enter | Edit::Cancel if raw.listeners.contains_key("keydown") => {
                let key = if matches!(edit, Edit::Enter) {
                    "Enter"
                } else {
                    "Escape"
                };
                self.send(
                    id,
                    "keydown",
                    EventDetail {
                        key: Some(key.into()),
                        ..Default::default()
                    },
                    cx,
                );
            }
            _ => {}
        }
    }

    pub(super) fn colour_activity_open(&self) -> bool {
        self.colour.is_some() || self.colour_kernel_open || self.colour_listener_tickets > 0
    }

    pub(super) fn settle_colour(&mut self, cx: &mut Context<Self>) -> bool {
        self.revalidate_colour(cx);
        if let Some((_, slot)) = &self.colour {
            slot.picker.update(cx, |picker, cx| picker.finish(true, cx));
        }
        self.colour_activity_open()
    }

    fn revalidate_colour(&mut self, cx: &mut Context<Self>) {
        let stale = self.colour.as_ref().and_then(|(id, slot)| {
            let Some(raw) = self.publication.surface.node(*id) else {
                return Some(slot.picker.clone());
            };
            let Some(node) = self.prepared.node(*id) else {
                return Some(slot.picker.clone());
            };
            if node.component != Some(Component::ColourWell) {
                return Some(slot.picker.clone());
            }
            let listener = raw.listeners.contains_key("change");
            let binding = node
                .binding
                .clone()
                .filter(|_| !node.local_change && !listener);
            (slot.target.semantic != node.semantic
                || slot.target.binding != binding
                || slot.target.disabled != node.disabled
                || slot.target.listener != listener)
                .then_some(slot.picker.clone())
        });
        if let Some(picker) = stale {
            picker.update(cx, |picker, cx| picker.finish_invalidated(true, cx));
        }
    }

    fn scrub_pump(&mut self, cx: &mut Context<Self>) {
        if self.scrub_busy {
            return;
        }
        let Some(mut op) = self.scrub_ops.pop_front() else {
            return;
        };
        while matches!(op, ScrubOp::Value(..))
            && matches!(self.scrub_ops.front(), Some(ScrubOp::Value(..)))
        {
            op = self.scrub_ops.pop_front().unwrap();
        }
        self.scrub_busy = true;
        let runtime = self.runtime.clone();
        let cleanup_runtime = runtime.clone();
        let panel = self.publication.panel.clone();
        let cleanup_panel = panel.clone();
        let gesture = self.scrub_gesture;
        let finishing = matches!(op, ScrubOp::Finish(_));
        let finishing_gesture = finishing.then_some(gesture).flatten();
        let begin_owner = match &op {
            ScrubOp::Begin(_, owner) => Some(*owner),
            _ => None,
        };
        let owner = begin_owner.or(self.scrub_owner);
        if begin_owner.is_some() {
            self.scrub_owner = begin_owner;
        }
        crate::interaction_work::spawn!(cx, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    match (op, gesture) {
                        (ScrubOp::Begin(label, _), _) => {
                            let ack = runtime
                                .scrub_begin(&panel, label.as_deref())
                                .map_err(|e| e.to_string())?
                                .await
                                .ok_or("Kernel closed")?
                                .map_err(|e| e.to_string())?;
                            let started = match ack.reply {
                                pm_kernel::Reply::Gesture(id) => id,
                                pm_kernel::Reply::Throw(error) => {
                                    return Err(error.to_string());
                                }
                                _ => return Err("Scrub gesture was refused".to_owned()),
                            };
                            Ok::<(Option<pm_kernel::Ack>, Option<u64>), String>((
                                None,
                                Some(started),
                            ))
                        }
                        (ScrubOp::Value(handle, value), Some(gesture)) => {
                            let ack = runtime
                                .scrub_step(&panel, &handle, gesture, value)
                                .map_err(|e| e.to_string())?
                                .await
                                .ok_or("Kernel closed")?
                                .map_err(|e| e.to_string())?;
                            Ok((Some(ack), Some(gesture)))
                        }
                        (ScrubOp::Value(handle, value), None) => {
                            let begin_ack = runtime
                                .scrub_begin(&panel, None)
                                .map_err(|e| e.to_string())?
                                .await
                                .ok_or("Kernel closed")?
                                .map_err(|e| e.to_string())?;
                            let new_gesture = match begin_ack.reply {
                                pm_kernel::Reply::Gesture(id) => id,
                                pm_kernel::Reply::Throw(error) => {
                                    return Err(error.to_string());
                                }
                                _ => return Err("Scrub gesture was refused".to_owned()),
                            };
                            let step = match runtime.scrub_step(&panel, &handle, new_gesture, value)
                            {
                                Ok(pending) => pending.await,
                                Err(error) => {
                                    if let Ok(pending) =
                                        runtime.scrub_finish(&panel, new_gesture, true)
                                    {
                                        let _ = pending.await;
                                    }
                                    return Err(error.to_string());
                                }
                            };
                            let step_ack = match step {
                                Some(Ok(ack)) => ack,
                                Some(Err(error)) => {
                                    if let Ok(pending) =
                                        runtime.scrub_finish(&panel, new_gesture, true)
                                    {
                                        let _ = pending.await;
                                    }
                                    return Err(error.to_string());
                                }
                                None => {
                                    if let Ok(pending) =
                                        runtime.scrub_finish(&panel, new_gesture, true)
                                    {
                                        let _ = pending.await;
                                    }
                                    return Err("Kernel closed".to_owned());
                                }
                            };
                            Ok((Some(step_ack), Some(new_gesture)))
                        }
                        (ScrubOp::Finish(commit), Some(gesture)) => {
                            let ack = runtime
                                .scrub_finish(&panel, gesture, commit)
                                .map_err(|e| e.to_string())?
                                .await
                                .ok_or("Kernel closed")?
                                .map_err(|e| e.to_string())?;
                            Ok((Some(ack), None))
                        }
                        (ScrubOp::Finish(_), None) => Ok((None, None)),
                    }
                })
                .await;
            let cleanup_gesture = match &result {
                Ok((_, opened)) => (*opened).or(gesture),
                Err(_) => gesture,
            }
            .filter(|_| !finishing);
            let finish_acknowledged = finishing && result.is_ok();
            let updated = this.update(cx, |view, cx| {
                view.scrub_busy = false;
                if finish_acknowledged && finishing_gesture == view.scrub_gesture {
                    view.scrub_gesture = None;
                    view.scrub_owner = None;
                    if owner == Some(ScrubOwner::Colour) && !queued_colour_begin(&view.scrub_ops) {
                        view.colour_kernel_open = false;
                    }
                }
                match result {
                    Ok((ack, opened)) => {
                        if let Some(id) = opened {
                            view.scrub_gesture = Some(id);
                            if begin_owner.is_some() {
                                view.scrub_owner = begin_owner;
                            }
                        }
                        if let Some(ack) = ack
                            && let pm_kernel::Reply::Throw(error) = ack.reply
                        {
                            eprintln!("Panel scrub: {error}");
                        }
                    }
                    Err(error) => {
                        if begin_owner.is_some() {
                            view.scrub_owner = None;
                        }
                        if begin_owner == Some(ScrubOwner::Colour) {
                            view.colour_kernel_open = false;
                        }
                        eprintln!("Panel scrub: {error}");
                    }
                }
                if view.scrub_ops.is_empty()
                    && view.scrub_gesture.is_some()
                    && view.grade_drag.is_none()
                    && !view.fields.values().any(|slot| slot.gesture_open)
                    && !view.colour_kernel_open
                {
                    view.scrub_ops.push_back(ScrubOp::Finish(true));
                }
                view.scrub_pump(cx);
            });
            if updated.is_err()
                && let Some(gesture) = cleanup_gesture
            {
                std::thread::spawn(move || {
                    if let Ok(pending) = cleanup_runtime.scrub_finish(&cleanup_panel, gesture, true)
                    {
                        pollster::block_on(async move {
                            let _ = pending.await;
                        });
                    }
                });
            }
        })
        .detach();
    }

    fn control_sample_target(
        &mut self,
        id: Id,
        target: &ColourTarget,
        event: &str,
        value: Value,
        cx: &mut Context<Self>,
    ) {
        #[cfg(test)]
        self.events.push((id, event.into(), value.clone()));
        let result = if target.listener {
            self.runtime.queue_activation(
                &self.publication.panel,
                target.generation,
                target.revision,
                id,
                target.semantic.as_deref(),
                event,
                EventDetail {
                    value: Some(value),
                    ..Default::default()
                },
                true,
            )
        } else if event == "change"
            && let Some(binding) = target.binding.as_deref()
        {
            self.runtime
                .write_sample(&self.publication.panel, binding, value)
        } else {
            return;
        };
        if let Ok(ticket) = result {
            let listener = target.listener;
            if listener {
                self.colour_listener_tickets += 1;
            }
            cx.spawn(async move |this, cx| {
                let _ = ticket.await;
                if listener {
                    let _ = this.update(cx, |view, _| {
                        view.colour_listener_tickets =
                            view.colour_listener_tickets.saturating_sub(1);
                    });
                }
            })
            .detach();
        }
    }

    fn change_target(
        &mut self,
        id: Id,
        target: &ColourTarget,
        value: Value,
        cx: &mut Context<Self>,
    ) {
        #[cfg(test)]
        if target.listener {
            self.events.push((id, "change".into(), value.clone()));
        }
        let result = if target.listener {
            self.runtime.queue_activation(
                &self.publication.panel,
                target.generation,
                target.revision,
                id,
                target.semantic.as_deref(),
                "change",
                EventDetail {
                    value: Some(value),
                    ..Default::default()
                },
                false,
            )
        } else if let Some(binding) = target.binding.as_deref() {
            self.runtime.write(&self.publication.panel, binding, value)
        } else {
            return;
        };
        if let Ok(ticket) = result {
            let listener = target.listener;
            if listener {
                self.colour_listener_tickets += 1;
            }
            cx.spawn(async move |this, cx| {
                let _ = ticket.await;
                if listener {
                    let _ = this.update(cx, |view, _| {
                        view.colour_listener_tickets =
                            view.colour_listener_tickets.saturating_sub(1);
                    });
                }
            })
            .detach();
        }
    }

    /// Control events carry no mutable window. Defer through the window
    /// handle remembered from the panel's render, then open the editor there.
    fn open_colour_deferred(&mut self, id: Id, cx: &mut Context<Self>) {
        let Some(window) = self.window else {
            return;
        };
        let view = cx.entity().downgrade();
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| {
                let _ = view.update(cx, |view, cx| view.open_colour_in_window(id, window, cx));
            });
        });
    }

    fn open_colour_in_window(&mut self, id: Id, window: &mut Window, cx: &mut Context<Self>) {
        self.window = Some(window.window_handle());
        self.open_colour(id, window, cx);
    }

    fn open_colour(&mut self, id: Id, window: &mut Window, cx: &mut Context<Self>) {
        if self.colour.is_some() {
            return;
        }
        let Some(raw) = self.publication.surface.node(id) else {
            return;
        };
        let Some(node) = self.prepared.node(id) else {
            return;
        };
        if node.disabled {
            return;
        }
        let listener = raw.listeners.contains_key("change");
        let binding = node
            .binding
            .clone()
            .filter(|_| !node.local_change && !listener);
        let undo = raw
            .props
            .get("label")
            .and_then(Value::as_str)
            .and_then(undo_name_of);
        let initial = raw
            .props
            .get("value")
            .cloned()
            .unwrap_or_else(|| json!("#808080"));
        let color = raw
            .props
            .get("value")
            .and_then(Value::as_str)
            .and_then(|text| Color::parse_draft(text, "Hex", 1.))
            .unwrap_or(Color([0.5, 0.5, 0.5, 1.]));
        let target = ColourTarget {
            generation: self.publication.generation,
            revision: self.publication.surface.revision(),
            semantic: node.semantic.clone(),
            binding,
            disabled: node.disabled,
            listener,
            initial,
        };
        let picker = cx.new(|cx| {
            Picker::new(
                color,
                self.table.tokens.clone(),
                window,
                colour_picker::portal_sample_source(),
                cx,
            )
        });
        let event_target = target.clone();
        let bound_edit = Cell::new(false);
        let events = cx.subscribe(&picker, move |view, _, edit, cx| {
            if !view.colour.as_ref().is_some_and(|(open, _)| *open == id) {
                return;
            }
            let target = event_target.clone();
            match edit {
                colour_picker::Edit::Begin if target.binding.is_some() => {
                    bound_edit.set(true);
                    view.colour_kernel_open = true;
                    view.scrub_ops
                        .push_back(ScrubOp::Begin(undo.clone(), ScrubOwner::Colour));
                    view.scrub_pump(cx);
                }
                colour_picker::Edit::Value(hex) => {
                    if let Some(binding) = target.binding.clone() {
                        view.scrub_ops
                            .push_back(ScrubOp::Value(binding, json!(hex)));
                        view.scrub_pump(cx);
                    } else {
                        view.control_sample_target(id, &target, "change", json!(hex), cx);
                    }
                }
                colour_picker::Edit::CancelDrag => {
                    if bound_edit.replace(false) {
                        while matches!(view.scrub_ops.back(), Some(ScrubOp::Value(..))) {
                            view.scrub_ops.pop_back();
                        }
                        view.scrub_ops.push_back(ScrubOp::Finish(false));
                        view.scrub_pump(cx);
                    } else if target.binding.is_none() {
                        let initial = target.initial.clone();
                        view.control_sample_target(id, &target, "change", initial, cx);
                    }
                }
                colour_picker::Edit::Finish(commit) => {
                    if !commit && target.binding.is_none() {
                        let initial = target.initial.clone();
                        view.change_target(id, &target, initial, cx);
                    }
                    if bound_edit.replace(false) {
                        view.scrub_ops.push_back(ScrubOp::Finish(*commit));
                        view.scrub_pump(cx);
                    }
                    view.colour = None;
                    cx.notify();
                }
                colour_picker::Edit::Begin | colour_picker::Edit::Sample => {}
            }
        });
        self.colour = Some((
            id,
            ColourSlot {
                picker,
                target,
                _events: events,
            },
        ));
        cx.notify();
    }

    pub fn end_drag(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.dragging.take() {
            self.send(id, "dragend", EventDetail::default(), cx);
        }
    }

    pub fn scroll_to_start(&mut self, cx: &mut Context<Self>) {
        for scroll in self.scrolls.values() {
            scroll.set_offset(point(px(0.), px(0.)));
        }
        cx.notify();
    }

    fn send(&mut self, target: Id, event: &str, detail: EventDetail, cx: &mut Context<Self>) {
        #[cfg(test)]
        if let Some(value) = detail.value.clone() {
            self.events.push((target, event.into(), value));
        }
        let result = self.runtime.queue_activation(
            &self.publication.panel,
            self.publication.generation,
            self.publication.surface.revision(),
            target,
            self.prepared
                .node(target)
                .and_then(|node| node.semantic.as_deref()),
            event,
            detail,
            event == "input",
        );
        if let Ok(ticket) = result {
            let panel = self.publication.panel.clone();
            cx.spawn(async move |_, _| {
                if let Err(error) = ticket.await {
                    eprintln!("Panel {panel} event: {error}");
                }
            })
            .detach();
        }
    }

    fn undo_name(&self, id: Id) -> Option<String> {
        undo_name_of(
            self.publication
                .surface
                .node(id)?
                .props
                .get("label")?
                .as_str()?,
        )
    }

    fn grade_binding(&self, id: Id) -> Option<SharedString> {
        self.prepared
            .node(id)
            .and_then(|node| node.binding.clone().filter(|_| !node.local_change))
    }

    fn grade_kernel_value(&mut self, binding: SharedString, value: Value, cx: &mut Context<Self>) {
        self.scrub_ops.push_back(ScrubOp::Value(binding, value));
        self.scrub_pump(cx);
    }

    fn grade_press(&mut self, id: Id, event: &MouseDownEvent, cx: &mut Context<Self>) {
        let Some(node) = self.prepared.node(id).cloned() else {
            return;
        };
        if node.disabled {
            return;
        }
        let Some(bounds) = self.grade_drawn.borrow().get(&id).copied() else {
            return;
        };
        let kit = node.kit.clone();
        let mut binding = self.grade_binding(id);
        let local = binding.is_none();
        let tokens = self.table.tokens.clone();
        if event.click_count == 2 && !local {
            let mut strip_hit = None;
            if let Kit::Wheel {
                neutral,
                master_strip: Some((_, _, strip_binding)),
                ..
            } = &kit
            {
                let (_, strip) = grade::wheel_parts(bounds, true, &tokens);
                if strip.is_some_and(|strip| strip.contains(&event.position)) {
                    strip_hit = Some((strip_binding.clone(), json!(neutral)));
                }
            }
            let (binding, neutral) = if let Some(hit) = strip_hit {
                hit
            } else {
                let Some(binding) = binding.clone() else {
                    return;
                };
                let neutral = match &kit {
                    Kit::Wheel { neutral, .. } => json!([neutral, neutral, neutral]),
                    Kit::Curve { values, .. } => json!(
                        grade::Curve {
                            points: vec![(0., 0.), (1., 1.)]
                        }
                        .values(values)
                    ),
                    Kit::Pad { min, max, .. } => json!(grade::pad_point((0.5, 0.5), *min, *max)),
                    Kit::Ramp {
                        midpoint: Some(_),
                        range,
                        ..
                    } => json!(range[0] + (range[1] - range[0]) / 2.),
                    _ => return,
                };
                (binding, neutral)
            };
            self.scrub_ops
                .push_back(ScrubOp::Begin(self.undo_name(id), ScrubOwner::Number));
            self.scrub_ops.push_back(ScrubOp::Value(binding, neutral));
            self.scrub_ops.push_back(ScrubOp::Finish(true));
            self.scrub_pump(cx);
            return;
        }
        let kind = match &kit {
            Kit::Wheel {
                rgb,
                neutral,
                range,
                master_strip,
                ..
            } => {
                if let Some((value, master_range, strip_binding)) = master_strip {
                    let (square, strip) = grade::wheel_parts(bounds, true, &tokens);
                    if let Some(strip) = strip.filter(|strip| strip.contains(&event.position)) {
                        let (from, to, _) =
                            grade::master_layout(strip, grade::wheel_diameter(square), &tokens);
                        binding = Some(strip_binding.clone());
                        GradeDrag::Master {
                            from: grade::master_place(*value, *master_range, *neutral),
                            travel: f32::from(to - from).max(1.),
                            range: *master_range,
                            neutral: *neutral,
                            live: *value,
                        }
                    } else {
                        GradeDrag::Wheel {
                            from: grade::puck(*rgb, *neutral),
                            reach: grade::wheel_reach(grade::wheel_diameter(square), &tokens),
                            keep: *rgb,
                            neutral: *neutral,
                            range: *range,
                            live: *rgb,
                        }
                    }
                } else {
                    GradeDrag::Wheel {
                        from: grade::puck(*rgb, *neutral),
                        reach: grade::wheel_reach(grade::wheel_diameter(bounds), &tokens),
                        keep: *rgb,
                        neutral: *neutral,
                        range: *range,
                        live: *rgb,
                    }
                }
            }
            Kit::Curve { values, .. } => {
                let graph = curve_graph(bounds, &tokens);
                let original = grade::Curve::from_values(values);
                let hit = tokens.metrics.hit / 2.;
                let nearest = original
                    .points
                    .iter()
                    .enumerate()
                    .map(|(index, point)| {
                        let at = graph.to_point((point.0.clamp(0., 1.), point.1.clamp(0., 1.)));
                        (index, {
                            let delta = at - event.position;
                            f32::from(delta.x).hypot(f32::from(delta.y))
                        })
                    })
                    .filter(|(_, distance)| *distance <= hit)
                    .min_by(|a, b| a.1.total_cmp(&b.1))
                    .map(|(index, _)| index);
                let (mut live, point, added) = match nearest {
                    Some(index) => (original.clone(), index, false),
                    None if original.points.len() < grade::CURVE_POINTS
                        && graph.area.contains(&event.position) =>
                    {
                        let (x, y) = graph.to_value(event.position);
                        let mut curve = original.clone();
                        curve.points.push((x.clamp(0., 1.), y.clamp(0., 1.)));
                        let index = curve.points.len() - 1;
                        curve.points[index].0 = place_curve_point(&curve, index, x);
                        (curve, index, true)
                    }
                    None => return,
                };
                let from = live.points[point];
                if added {
                    live.points[point] = (precise(from.0), precise(from.1));
                }
                let drag = GradeDrag::Curve {
                    graph,
                    rest: values.clone(),
                    original: if added { live.clone() } else { original },
                    point,
                    from: live.points[point],
                    at: event.position,
                    live,
                    leaving: false,
                };
                if added && let Some(binding) = binding.clone() {
                    if let GradeDrag::Curve { live, rest, .. } = &drag {
                        self.scrub_ops
                            .push_back(ScrubOp::Begin(self.undo_name(id), ScrubOwner::Number));
                        self.scrub_ops
                            .push_back(ScrubOp::Value(binding, json!(live.values(rest))));
                        self.scrub_pump(cx);
                        self.grade_drag = Some(GradeDragState {
                            id,
                            binding: self.grade_binding(id),
                            start: event.position,
                            active: true,
                            original: kit,
                            kind: drag,
                        });
                        cx.notify();
                        return;
                    }
                }
                drag
            }
            Kit::Pad { min, max, .. } => GradeDrag::Pad {
                min: *min,
                max: *max,
                live: grade::pad_point(unit_in(bounds, event.position), *min, *max),
            },
            Kit::Ramp {
                midpoint: Some(_),
                range,
                ..
            } => {
                let (x, _) = unit_in(bounds, event.position);
                GradeDrag::Ramp {
                    range: *range,
                    live: ramp_value(x, *range),
                }
            }
            Kit::Ease {
                curve,
                thumbnail: false,
                ..
            } => {
                let shown = self
                    .ease_pending
                    .borrow()
                    .get(&id)
                    .filter(|(_, when)| when.elapsed().as_secs_f32() < 0.5)
                    .map_or(*curve, |(left, _)| *left);
                let graph = ease_graph(bounds, ease::range(&shown), &tokens);
                let Some(knob) =
                    ease::handle_at(&graph, &shown, event.position, tokens.metrics.hit / 2.)
                else {
                    return;
                };
                GradeDrag::Ease {
                    graph,
                    knob,
                    from: (shown[knob * 2], shown[knob * 2 + 1]),
                    at: event.position,
                    original: shown,
                    live: shown,
                }
            }
            _ => return,
        };
        let active = matches!(kind, GradeDrag::Pad { .. } | GradeDrag::Ramp { .. });
        self.grade_drag = Some(GradeDragState {
            id,
            binding: binding.clone(),
            start: event.position,
            active,
            original: kit,
            kind,
        });
        if active {
            if binding.is_some() {
                self.scrub_ops
                    .push_back(ScrubOp::Begin(self.undo_name(id), ScrubOwner::Number));
            }
            let value = self.grade_drag.as_ref().and_then(|drag| match &drag.kind {
                GradeDrag::Pad { live, .. } => Some(json!(live)),
                GradeDrag::Ramp { live, .. } => Some(json!(live)),
                _ => None,
            });
            if let Some(value) = value {
                if let Some(binding) = binding.clone() {
                    self.grade_kernel_value(binding, value, cx);
                } else {
                    self.send(
                        id,
                        "input",
                        EventDetail {
                            value: Some(value),
                            ..Default::default()
                        },
                        cx,
                    );
                }
            }
        }
        cx.notify();
    }

    fn grade_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if event.pressed_button != Some(MouseButton::Left) {
            return;
        }
        let threshold = self.table.tokens.metrics.drag_threshold;
        let off = self.table.tokens.metrics.hit;
        let Some(mut drag) = self.grade_drag.take() else {
            return;
        };
        if let GradeDrag::Ease {
            graph,
            knob,
            from,
            at,
            live,
            ..
        } = &mut drag.kind
        {
            let here = graph.to_value(event.position);
            let pressed = graph.to_value(*at);
            let fine = if event.modifiers.alt { 0.1 } else { 1. };
            let (x, y) = ease::place(
                (
                    from.0 + (here.0 - pressed.0) * fine,
                    from.1 + (here.1 - pressed.1) * fine,
                ),
                (graph.min, graph.max),
                event.modifiers.shift,
            );
            if (live[*knob * 2], live[*knob * 2 + 1]) == (x, y) {
                self.grade_drag = Some(drag);
                return;
            }
            live[*knob * 2] = x;
            live[*knob * 2 + 1] = y;
            drag.active = true;
            let id = drag.id;
            let value = json!(*live);
            self.ease_pending
                .borrow_mut()
                .insert(id, (*live, std::time::Instant::now()));
            self.grade_drag = Some(drag);
            self.send(
                id,
                "input",
                EventDetail {
                    value: Some(value),
                    ..Default::default()
                },
                cx,
            );
            cx.notify();
            return;
        }
        let delta = event.position - drag.start;
        let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
        if !drag.active {
            if dx.hypot(dy) < threshold {
                self.grade_drag = Some(drag);
                return;
            }
            drag.active = true;
            if drag.binding.is_some() {
                self.scrub_ops
                    .push_back(ScrubOp::Begin(self.undo_name(drag.id), ScrubOwner::Number));
            }
        }
        let fine = if event.modifiers.alt { 0.1 } else { 1. };
        let value = match &mut drag.kind {
            GradeDrag::Wheel {
                from,
                reach,
                keep,
                neutral,
                range,
                live,
            } => {
                let puck = grade::unit((
                    from.0 + (dx / *reach) as f64 * fine,
                    from.1 - (dy / *reach) as f64 * fine,
                ));
                *live = grade::channels(puck, *keep, *neutral, *range);
                json!(live)
            }
            GradeDrag::Master {
                from,
                travel,
                range,
                neutral,
                live,
            } => {
                let place = *from + (dx / *travel) as f64 * fine;
                *live = precise(grade::master_value(place, *range, *neutral));
                json!(*live)
            }
            GradeDrag::Curve {
                graph,
                rest,
                original,
                point,
                from,
                at,
                live,
                leaving,
            } => {
                let area = graph.area;
                let outside = event.position.x < area.left() - px(off)
                    || event.position.x > area.right() + px(off)
                    || event.position.y < area.top() - px(off)
                    || event.position.y > area.bottom() + px(off);
                *leaving = outside && original.points.len() > 2;
                let mut next = original.clone();
                if *leaving {
                    next.points.remove(*point);
                } else {
                    let here = graph.to_value(event.position);
                    let pressed = graph.to_value(*at);
                    let x = from.0 + (here.0 - pressed.0) * fine;
                    let y = from.1 + (here.1 - pressed.1) * fine;
                    next.points[*point] = (
                        place_curve_point(original, *point, x),
                        precise(y.clamp(0., 1.)),
                    );
                }
                *live = next;
                json!(live.values(rest))
            }
            GradeDrag::Pad { min, max, live } => {
                let bounds = self.grade_drawn.borrow().get(&drag.id).copied();
                let Some(bounds) = bounds else {
                    self.grade_drag = Some(drag);
                    return;
                };
                *live = grade::pad_point(unit_in(bounds, event.position), *min, *max);
                json!(live)
            }
            GradeDrag::Ramp { range, live } => {
                let bounds = self.grade_drawn.borrow().get(&drag.id).copied();
                let Some(bounds) = bounds else {
                    self.grade_drag = Some(drag);
                    return;
                };
                let (x, _) = unit_in(bounds, event.position);
                *live = ramp_value(x, *range);
                json!(*live)
            }
            GradeDrag::Ease {
                graph,
                knob,
                from,
                at,
                live,
                ..
            } => {
                let here = graph.to_value(event.position);
                let pressed = graph.to_value(*at);
                let (x, y) = ease::place(
                    (
                        from.0 + (here.0 - pressed.0) * fine,
                        from.1 + (here.1 - pressed.1) * fine,
                    ),
                    (graph.min, graph.max),
                    event.modifiers.shift,
                );
                live[*knob * 2] = x;
                live[*knob * 2 + 1] = y;
                json!(live)
            }
        };
        let id = drag.id;
        let binding = drag.binding.clone();
        let local = binding.is_none();
        self.grade_drag = Some(drag);
        if let Some(binding) = binding {
            self.grade_kernel_value(binding, value, cx);
        } else if local {
            self.send(
                id,
                "input",
                EventDetail {
                    value: Some(value),
                    ..Default::default()
                },
                cx,
            );
        }
        cx.notify();
    }

    pub(super) fn cancel_grade(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(drag) = self.grade_drag.take() else {
            return false;
        };
        if drag.active && drag.binding.is_some() {
            while matches!(self.scrub_ops.back(), Some(ScrubOp::Value(..))) {
                self.scrub_ops.pop_back();
            }
            self.scrub_ops.push_back(ScrubOp::Finish(false));
            self.scrub_pump(cx);
        } else if drag.active {
            let original = match &drag.original {
                Kit::Wheel { rgb, .. } => Some(json!(rgb)),
                Kit::Curve { values, .. } => Some(json!(values)),
                Kit::Pad { point, .. } => Some(json!(point)),
                Kit::Ramp { midpoint, .. } => midpoint.map(|value| json!(value)),
                Kit::Ease { curve, .. } => Some(json!(match &drag.kind {
                    GradeDrag::Ease { original, .. } => *original,
                    _ => *curve,
                })),
                _ => None,
            };
            if let Some(value) = original {
                if let Kit::Ease { .. } = &drag.original
                    && let Ok(curve) = serde_json::from_value::<[f64; 4]>(value.clone())
                {
                    self.ease_pending
                        .borrow_mut()
                        .insert(drag.id, (curve, std::time::Instant::now()));
                }
                self.send(
                    drag.id,
                    "input",
                    EventDetail {
                        value: Some(value),
                        ..Default::default()
                    },
                    cx,
                );
            }
        }
        cx.notify();
        true
    }

    fn grade_release(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.grade_drag.take() else {
            return;
        };
        if !drag.active {
            return;
        }
        if drag.binding.is_some() {
            self.scrub_ops.push_back(ScrubOp::Finish(true));
            self.scrub_pump(cx);
        } else {
            let value = match &drag.kind {
                GradeDrag::Ease { live, original, .. } if live != original => Some(json!(live)),
                _ => None,
            };
            if let Some(value) = value {
                if let Ok(curve) = serde_json::from_value::<[f64; 4]>(value.clone()) {
                    self.ease_pending
                        .borrow_mut()
                        .insert(drag.id, (curve, std::time::Instant::now()));
                }
                self.send(
                    drag.id,
                    "change",
                    EventDetail {
                        value: Some(value),
                        ..Default::default()
                    },
                    cx,
                );
            }
        }
        cx.notify();
    }

    fn grade_canvas(
        &self,
        id: Id,
        kit: &Kit,
        disabled: bool,
        owner: &gpui::WeakEntity<Self>,
    ) -> Option<AnyElement> {
        if !matches!(
            kit,
            Kit::Wheel { .. }
                | Kit::Curve { .. }
                | Kit::Pad { .. }
                | Kit::Ramp { .. }
                | Kit::Ease { .. }
        ) {
            return None;
        }
        let tokens = self.table.tokens.clone();
        let tokens2 = tokens.clone();
        let drawn = self.grade_drawn.clone();
        let grade_motion = self.grade_motion.clone();
        let ease_pending = self.ease_pending.clone();
        let ease_seen = self.ease_seen.clone();
        let drag = self
            .grade_drag
            .as_ref()
            .filter(|drag| drag.id == id)
            .map(|drag| drag.kind.clone());
        let look = grade::Look {
            disabled,
            active: drag.is_some(),
        };
        let kit_paint = kit.clone();
        let paint = move |bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App| match (
            &kit_paint, &drag,
        ) {
            (
                Kit::Wheel {
                    rgb,
                    neutral,
                    master,
                    master_strip,
                    ..
                },
                drag,
            ) => {
                let (rgb, dragged) = match drag {
                    Some(GradeDrag::Wheel { live, .. }) => (*live, true),
                    _ => (*rgb, false),
                };
                let strip = master_strip.as_ref().map(|(value, range, _)| match drag {
                    Some(GradeDrag::Master { live, .. }) => (*live, *range, true),
                    _ => (*value, *range, false),
                });
                let master = match strip {
                    Some((value, range, true)) => {
                        let span = if value >= *neutral {
                            range[1] - *neutral
                        } else {
                            *neutral - range[0]
                        };
                        Some(((value - *neutral) / span.max(1e-9)).clamp(-1., 1.))
                    }
                    _ => *master,
                };
                let (square, below) = grade::wheel_parts(bounds, strip.is_some(), &tokens);
                let puck = settle_wheel(
                    &grade_motion,
                    id,
                    grade::puck(rgb, *neutral),
                    dragged,
                    &tokens,
                    window,
                );
                grade::paint_wheel(
                    square,
                    puck,
                    master,
                    grade::Look {
                        active: dragged,
                        ..look
                    },
                    &tokens,
                    window,
                    cx,
                );
                if let (Some(below), Some((value, range, held))) = (below, strip) {
                    grade::paint_master(
                        below,
                        grade::wheel_diameter(square),
                        value,
                        range,
                        *neutral,
                        grade::Look {
                            active: held,
                            ..look
                        },
                        &tokens,
                        window,
                        cx,
                    );
                }
            }
            (Kit::Curve { values, channel }, drag) => {
                let (curve, held, leaving) = match drag {
                    Some(GradeDrag::Curve {
                        live,
                        point,
                        leaving,
                        ..
                    }) => (live.clone(), Some(*point), *leaving),
                    _ => (grade::Curve::from_values(values), None, false),
                };
                grade::paint_curve(
                    curve_graph(bounds, &tokens),
                    &curve,
                    *channel,
                    held,
                    leaving,
                    look,
                    &tokens,
                    window,
                );
            }
            (Kit::Pad { point, min, max }, drag) => {
                let point = match drag {
                    Some(GradeDrag::Pad { live, .. }) => *live,
                    _ => *point,
                };
                grade::paint_pad(
                    bounds,
                    grade::pad_unit(point, *min, *max),
                    look,
                    &tokens,
                    window,
                );
            }
            (
                Kit::Ramp {
                    start,
                    end,
                    midpoint,
                    range,
                },
                drag,
            ) => {
                let at = match drag {
                    Some(GradeDrag::Ramp { live, .. }) => Some(*live),
                    _ => *midpoint,
                };
                let unit = at.map(|value| (value - range[0]) / (range[1] - range[0]).max(1e-9));
                grade::paint_ramp(bounds, *start, *end, unit, look, &tokens, window);
            }
            (
                Kit::Ease {
                    curve,
                    thumbnail: true,
                    ..
                },
                _,
            ) => {
                let mut tokens = tokens.clone();
                if disabled {
                    tokens.colors.text = tokens.colors.muted;
                }
                ease::paint_thumbnail(bounds, curve, &tokens, window);
            }
            (Kit::Ease { curve, preview, .. }, drag) => {
                let published = *curve;
                let (curve, held, range) = match drag {
                    Some(GradeDrag::Ease {
                        live, knob, graph, ..
                    }) => (*live, Some(*knob), Some((graph.min, graph.max))),
                    _ => {
                        let mut pending = ease_pending.borrow_mut();
                        let left = pending
                            .get(&id)
                            .filter(|(left, when)| {
                                *left != published && when.elapsed().as_secs_f32() < 0.5
                            })
                            .map(|(left, _)| *left);
                        if left.is_none() {
                            pending.remove(&id);
                        }
                        (left.unwrap_or(published), None, None)
                    }
                };
                let now = std::time::Instant::now();
                let since = {
                    let mut seen = ease_seen.borrow_mut();
                    let entry = seen.entry(id).or_insert((curve, now));
                    if entry.0 != curve {
                        *entry = (curve, now);
                    }
                    now.duration_since(entry.1).as_secs_f32()
                };
                let dragging = held.is_some();
                let dot = if tokens.accessibility.reduce_motion {
                    None
                } else if dragging {
                    Some(((since % (EASE_PREVIEW + 0.4)) / EASE_PREVIEW).min(1.) as f64)
                } else if since < EASE_PREVIEW + 0.4 {
                    Some((since / EASE_PREVIEW).min(1.) as f64)
                } else {
                    None
                };
                if dot.is_some() {
                    window.request_animation_frame();
                }
                let graph = ease_graph(
                    bounds,
                    range.unwrap_or_else(|| ease::range(&curve)),
                    &tokens,
                );
                ease::paint_editor(
                    graph,
                    &curve,
                    ease::Look {
                        disabled,
                        held,
                        dot,
                    },
                    &tokens,
                    window,
                );
                if let Some(preview) = preview {
                    ease::paint_ghost(graph, preview, &tokens, window);
                }
            }
            _ => {}
        };
        let kit_measure = kit.clone();
        let down_owner = owner.clone();
        let move_owner = owner.clone();
        let up_owner = owner.clone();
        Some(
            canvas(
                move |bounds, window, _| {
                    let was = drawn.borrow_mut().insert(id, bounds);
                    let width = |bounds: Bounds<Pixels>| f32::from(bounds.size.width);
                    let wants = grade_side(&kit_measure, width(bounds), &tokens2);
                    if was.is_none_or(|was| (width(was) - width(bounds)).abs() > 0.5)
                        && (wants - f32::from(bounds.size.height)).abs() > 0.5
                    {
                        window.refresh();
                    }
                },
                move |bounds, _, window, cx| {
                    let down_view = down_owner.clone();
                    window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
                        if phase != DispatchPhase::Capture {
                            return;
                        }
                        let _ = down_view.update(cx, |view, cx| {
                            if event.button == MouseButton::Right {
                                if view.cancel_grade(cx) {
                                    cx.stop_propagation();
                                }
                            } else if event.button == MouseButton::Left && view.grade_drag.is_some()
                            {
                                view.grade_release(cx);
                            }
                        });
                    });
                    let move_view = move_owner.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                        if phase == DispatchPhase::Capture {
                            let _ = move_view.update(cx, |view, cx| view.grade_move(event, cx));
                        }
                    });
                    let up_view = up_owner.clone();
                    window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                        if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                            let _ = up_view.update(cx, |view, cx| view.grade_release(cx));
                        }
                    });
                    paint(bounds, window, cx);
                },
            )
            .absolute()
            .inset_0()
            .into_any_element(),
        )
    }

    fn element(
        &mut self,
        id: Id,
        skip: Option<Id>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(node) = self
            .prepared
            .node(id)
            .cloned()
            .filter(|n| !n.hidden && skip != Some(id))
        else {
            return div().into_any_element();
        };
        let raw = self
            .publication
            .surface
            .node(id)
            .cloned()
            .expect("compiled node");
        let hosted_kind = (if node.component == Some(Component::ColourWell) {
            Some(pm_shell::control::Kind::Well)
        } else {
            crate::v4_control::control_kind(&self.publication.panel, &raw)
        })
        .filter(|kind| {
            matches!(
                kind,
                pm_shell::control::Kind::Popup
                    | pm_shell::control::Kind::Checkbox
                    | pm_shell::control::Kind::Switch
                    | pm_shell::control::Kind::Well
            )
        });
        let hosted = hosted_kind.map(|kind| self.hosted_control(&node, &raw, kind, cx));
        let field = self.editable(&node, window, cx);
        let tokens = &self.table.tokens;
        let mut element = div().id(("v4-linux", id));
        *element.style() = node.style.clone();
        if let Some(ax) = &node.ax {
            element = element
                .when_some(ax.role, |e, role| e.role(role))
                .when_some(ax.label.clone(), |e, label| e.aria_label(label))
                .when_some(ax.value.clone(), |e, value| e.aria_value(value))
                .when_some(ax.selected, |e, selected| e.aria_selected(selected))
                .when_some(ax.expanded, |e, expanded| e.aria_expanded(expanded))
                .aria_disabled(ax.disabled);
        }
        if node.scroll_y || node.scroll_x {
            element = element
                .track_scroll(self.scrolls.entry(id).or_default())
                .when(node.scroll_y, |e| e.overflow_y_scroll())
                .when(node.scroll_x, |e| e.overflow_x_scroll());
        }
        if let Some(symbol) = node.symbol.as_deref() {
            element = element.child(pm_shell::symbol::symbol(
                symbol,
                node.symbol_size,
                pm_shell::symbol::Weight::Regular,
                tokens.colors.secondary,
                window,
            ));
        }
        if let Some(field) = field {
            return element.child(field).into_any_element();
        }
        // A picture the host made (a Project panel thumbnail): it fills the
        // node, cropped to its shape; until it exists the node shows its fill.
        if let Some(path) = node
            .resource
            .as_ref()
            .and_then(|key| crate::media_thumbs::resolve(key))
        {
            let mut picture =
                img(path)
                    .absolute()
                    .inset_0()
                    .size_full()
                    .object_fit(if node.contain {
                        ObjectFit::Contain
                    } else {
                        ObjectFit::Cover
                    });
            picture.style().corner_radii = node.style.corner_radii.clone();
            element = element.child(picture);
        }
        if let Some(control) = hosted.clone() {
            element = element.child(control);
        }
        if let Kit::Swatch { color, keyline } = &node.kit {
            if hosted_kind != Some(pm_shell::control::Kind::Well) {
                let side = px(tokens.metrics.field - 2. * tokens.space.xs);
                let mut chip = div()
                    .size(side)
                    .rounded(px(tokens
                        .radius
                        .nested(tokens.metrics.inner_radius, tokens.space.xs)))
                    .shadow(vec![BoxShadow {
                        color: pm_shell::kit::ink(*keyline, 1.).into(),
                        offset: point(px(0.), px(0.)),
                        blur_radius: px(0.),
                        spread_radius: px(tokens.metrics.border),
                        inset: true,
                    }]);
                if let Some(color) = color {
                    chip = chip.bg(rgb(*color));
                }
                element = element.child(chip);
            }
            let anchors = self.colour_anchors.clone();
            element = element.relative().child(
                canvas(
                    move |bounds, _, _| {
                        anchors.borrow_mut().insert(id, bounds);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0()
                .size_full(),
            );
        }
        if let Some(thumbnail) = node.vector_thumbnail {
            element = element.child(thumbnail.element(tokens));
        }

        if let Some(drawing) =
            self.grade_canvas(id, &node.kit, node.disabled, &cx.entity().downgrade())
        {
            let width = self
                .grade_drawn
                .borrow()
                .get(&id)
                .map_or(0., |bounds| f32::from(bounds.size.width));
            let strip = match &node.kit {
                Kit::Wheel {
                    master_strip: Some(_),
                    ..
                } => grade::master_height(tokens) + tokens.metrics.gap,
                _ => 0.,
            };
            let thumbnail = matches!(
                node.kit,
                Kit::Ease {
                    thumbnail: true,
                    ..
                }
            );
            if !thumbnail {
                element = element.h(px(grade_side(&node.kit, width, tokens) + strip));
            }
            element = element.relative().child(drawing);
            if !node.disabled && !thumbnail {
                element = element.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        view.grade_press(id, event, cx);
                    }),
                );
            }
        }

        let label = (hosted_kind != Some(pm_shell::control::Kind::Popup))
            .then(|| {
                node.text
                    .or_else(|| node.rich.map(|rich| rich.text))
                    .or_else(|| node.number.map(|number| number.text(number.value).into()))
                    .or_else(|| {
                        (node.children.is_empty() && node.symbol.is_none())
                            .then(|| {
                                raw.props
                                    .get("label")
                                    .and_then(Value::as_str)
                                    .map(SharedString::from)
                            })
                            .flatten()
                    })
            })
            .flatten();
        let toggle = matches!(
            node.component,
            Some(Component::Checkbox | Component::Switch | Component::Toggle)
        ) && raw.listeners.contains_key("change");
        let hosted_toggle = matches!(
            hosted_kind,
            Some(pm_shell::control::Kind::Checkbox | pm_shell::control::Kind::Switch)
        );
        let checked = raw.props.get("value") == Some(&Value::Bool(true));
        if !hosted_toggle && (matches!(node.kit, Kit::Check(_)) || toggle) {
            let on = match node.kit {
                Kit::Check(on) => on,
                _ => checked,
            };
            element = element.child(match on {
                true => "✓",
                false => "□",
            });
        }
        if let Some(label) = label {
            element = element.child(label);
        }
        if !node.disabled
            && hosted_kind.is_none()
            && (toggle || node.events.click || node.events.double_click)
        {
            let wash = tokens.colors.hover;
            element = element
                .cursor_pointer()
                .focusable()
                .tab_stop(node.tab_index.unwrap_or(0) >= 0)
                .hover_style(move |style| style.bg(rgb(wash)))
                .on_click(cx.listener(move |view, click: &ClickEvent, _window, cx| {
                    cx.stop_propagation();
                    let count = click.click_count();
                    let event = if toggle {
                        "change"
                    } else if node.events.double_click && count >= 2 {
                        "doubleclick"
                    } else if node.events.click {
                        "click"
                    } else {
                        return;
                    };
                    let mut detail = pointer(click.position(), click.modifiers());
                    detail.click_count = Some(count as u64);
                    detail.value = toggle.then_some(json!(!checked));
                    view.send(id, event, detail, cx);
                }));
        }
        if !node.disabled && node.events.drag_start {
            let drag = PanelDrag {
                panel: self.publication.panel.clone(),
                label: raw
                    .props
                    .get("metadata")
                    .and_then(|metadata| metadata["dragLabel"].as_str())
                    .map(SharedString::from)
                    .or_else(|| node.ax.as_ref().and_then(|ax| ax.label.clone()))
                    .unwrap_or_else(|| "Media".into()),
                item: node.drag_item,
                tokens: tokens.clone(),
            };
            let view = cx.entity().downgrade();
            element = element.on_drag(drag, move |drag, _, _, cx| {
                let view = view.clone();
                cx.defer(move |cx| {
                    let _ = view.update(cx, |view, cx| {
                        view.dragging = Some(id);
                        view.send(id, "dragstart", EventDetail::default(), cx);
                    });
                });
                cx.new(|_| drag.clone())
            });
        }
        if !node.disabled && node.events.pointer_down {
            element = element.on_mouse_down(
                MouseButton::Right,
                cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    let mut detail = pointer(event.position, event.modifiers);
                    detail.button = Some(2);
                    detail.buttons = Some(2);
                    detail.click_count = Some(event.click_count as u64);
                    view.send(id, "pointerdown", detail, cx);
                }),
            );
        }
        if !node.disabled && node.events.context_menu {
            element = element.on_mouse_down(
                MouseButton::Right,
                cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    let mut detail = pointer(event.position, event.modifiers);
                    detail.button = Some(2);
                    view.send(id, "contextmenu", detail, cx);
                }),
            );
        }
        if !node.disabled && node.events.hover {
            element = element.on_hover(cx.listener(move |view, hovered: &bool, _, cx| {
                let event = if *hovered {
                    "pointerenter"
                } else {
                    "pointerleave"
                };
                view.send(id, event, EventDetail::default(), cx);
            }));
        }
        // File-manager drops reach targets that take files; the window's own
        // drop handler imports anything landing elsewhere. The panel's own
        // item drags use the same target for moves (into a bin).
        if !node.disabled && node.events.file_drop {
            let target = rgb(self.table.tokens.colors.selected_fill);
            let panel = self.publication.panel.clone();
            let own = move |drag: &PanelDrag| drag.panel == panel;
            let own_over = own.clone();
            element = element
                .on_drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(target))
                .on_drop(cx.listener(move |view, paths: &ExternalPaths, window, cx| {
                    cx.stop_propagation();
                    view.send(
                        id,
                        "drop",
                        file_drop(paths.paths(), window.modifiers().alt),
                        cx,
                    );
                }))
                .on_drag_over::<PanelDrag>(move |style, drag, _, _| {
                    if own_over(drag) {
                        style.bg(target)
                    } else {
                        style
                    }
                })
                .on_drop(cx.listener(move |view, drag: &PanelDrag, window, cx| {
                    if !own(drag) {
                        return;
                    }
                    cx.stop_propagation();
                    let detail = EventDetail {
                        alt_key: Some(window.modifiers().alt),
                        ..Default::default()
                    };
                    view.send(id, "dragover", detail.clone(), cx);
                    view.send(id, "drop", detail, cx);
                    view.end_drag(cx);
                }));
        }
        element
            .children(
                node.children
                    .into_iter()
                    .filter(|child| {
                        hosted_kind != Some(pm_shell::control::Kind::Popup) && Some(*child) != skip
                    })
                    .map(|child| self.element(child, skip, window, cx)),
            )
            .into_any_element()
    }
}

impl Render for PanelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.window = Some(window.window_handle());
        let skip = self.prepared.header.filter(|_| self.split_header);
        let ids = self
            .publication
            .surface
            .node(0)
            .map(|root| root.children.clone())
            .unwrap_or_default();
        let tokens = &self.table.tokens;
        let viewport = window.viewport_size();
        let colour = self.colour.as_ref().map(|(id, slot)| {
            let bounds = self
                .colour_anchors
                .borrow()
                .get(id)
                .copied()
                .unwrap_or_default();
            let width = px(tokens.metrics.color_picker_width);
            let height = px(tokens.metrics.color_picker_plane_height
                + tokens.metrics.control
                + 2. * tokens.space.md
                + tokens.space.sm);
            let margin = px(tokens.space.lg);
            let gap = px(tokens.space.sm);
            let x = (bounds.origin.x + bounds.size.width - width)
                .max(margin)
                .min((viewport.width - width - margin).max(margin));
            let below = bounds.origin.y + bounds.size.height + gap;
            let y = if below + height <= viewport.height - margin {
                below
            } else {
                (bounds.origin.y - gap - height).max(margin)
            };
            deferred(
                anchored()
                    .position(point(x, y))
                    .snap_to_window()
                    .child(slot.picker.clone()),
            )
            .priority(3)
        });
        div()
            .id("v4-linux-panel")
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .when_else(
                matches!(self.publication.panel.as_str(), "inspector" | "easing"),
                |element| {
                    element
                        .track_scroll(&self.inspector_scroll)
                        .overflow_y_scroll()
                },
                |element| element.overflow_hidden(),
            )
            .text_size(px(tokens.typography.body))
            .text_color(rgb(tokens.colors.text))
            .children(ids.into_iter().map(|id| {
                let content = self.element(id, skip, window, cx);
                if matches!(self.publication.panel.as_str(), "inspector" | "easing") {
                    div().flex_shrink_0().child(content).into_any_element()
                } else {
                    content
                }
            }))
            .when_some(colour, |element, colour| element.child(colour))
    }
}

/// A file drop as the panel's JS reads it (`public.file-url`, as on the web).
fn file_drop(paths: &[std::path::PathBuf], alt: bool) -> EventDetail {
    const FILES: &str = "public.file-url";
    let files = paths
        .iter()
        .map(|path| json!(path.to_string_lossy()))
        .collect();
    EventDetail {
        alt_key: Some(alt),
        drag: Some(DragData {
            types: vec![FILES.into()],
            data: BTreeMap::from([(FILES.to_owned(), Value::Array(files))]),
            effect: DragEffect::Copy,
        }),
        ..Default::default()
    }
}

fn undo_name_of(label: &str) -> Option<String> {
    let name = label
        .strip_suffix(" colour")
        .or_else(|| label.strip_suffix(" color"))
        .unwrap_or(label)
        .trim();
    (!name.is_empty()).then(|| name.to_owned())
}

fn pointer(at: Point<Pixels>, modifiers: Modifiers) -> EventDetail {
    EventDetail {
        x: Some(f64::from(f32::from(at.x))),
        y: Some(f64::from(f32::from(at.y))),
        button: Some(0),
        shift_key: Some(modifiers.shift),
        alt_key: Some(modifiers.alt),
        meta_key: Some(modifiers.secondary()),
        ctrl_key: Some(modifiers.control),
        ..Default::default()
    }
}

#[derive(Clone)]
pub(crate) struct PanelDrag {
    pub panel: String,
    pub label: SharedString,
    pub item: Option<SharedString>,
    tokens: Tokens,
}

impl Render for PanelDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let tokens = &self.tokens;
        div()
            .px(px(tokens.space.sm))
            .py(px(tokens.space.xs))
            .rounded(px(tokens.radius.sm))
            .bg(rgb(tokens.colors.floating))
            .border_1()
            .border_color(rgb(tokens.colors.separator))
            .text_color(rgb(tokens.colors.text))
            .text_size(px(tokens.typography.body))
            .child(self.label.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pm_surface::{Commit, Listener, Op, Surface};
    use serde_json::Map;
    use std::time::{Duration, Instant};

    fn colour_publication(change_listener: bool) -> Publication {
        let mut surface = Surface::default();
        let mut props = Map::new();
        props.insert("data-pm-component".into(), json!("colour-well"));
        props.insert("control".into(), json!("color"));
        props.insert("binding".into(), json!("colour"));
        props.insert("label".into(), json!("Colour"));
        props.insert("value".into(), json!("#FF0000"));
        let mut listeners = pm_surface::Listeners::new();
        if change_listener {
            listeners.insert(
                "change".into(),
                Listener {
                    bubble: true,
                    ..Default::default()
                },
            );
        }
        surface
            .apply(Commit {
                base_revision: 0,
                ops: vec![
                    Op::Create {
                        id: 1,
                        r#type: "button".into(),
                    },
                    Op::InsertBefore {
                        parent: 0,
                        id: 1,
                        before: None,
                    },
                    Op::SetProps {
                        id: 1,
                        patch: props,
                    },
                    Op::SetListeners {
                        id: 1,
                        flags: listeners,
                    },
                ],
            })
            .unwrap();
        Publication {
            panel: "colour-test".into(),
            generation: 1,
            surface: Arc::new(surface),
        }
    }

    fn runtime() -> (pm_kernel::KernelActor, Arc<Builtins>) {
        let actor = pm_kernel::KernelActor::spawn(pm_kernel::KernelConfig::default());
        let runtime = Builtins::application(actor.handle(), || {}, None).unwrap();
        (actor, Arc::new(runtime))
    }

    #[::core::prelude::v1::test]
    fn colour_popover_streams_live_change_and_cancel_restores() {
        let cx = &mut TestAppContext::single();
        let (actor, runtime) = runtime();
        let (view, vcx) = cx.add_window_view(|_, _cx| {
            PanelView::new(
                runtime.clone(),
                colour_publication(true),
                pm_shell::scale().clone(),
                false,
            )
        });
        vcx.run_until_parked();
        let control = view
            .read_with(vcx, |view, _| {
                view.controls.get(&1).map(|slot| slot.control.clone())
            })
            .expect("hosted colour well");
        control.update(vcx, |control, cx| control.press(cx));
        vcx.run_until_parked();
        let picker = view
            .read_with(vcx, |view, _| {
                view.colour.as_ref().map(|(_, slot)| slot.picker.clone())
            })
            .expect("colour popover");
        picker.update(vcx, |picker, cx| picker.edit_rgba([0., 1., 0., 1.], cx));
        vcx.run_until_parked();
        assert_eq!(
            view.read_with(vcx, |view, _| view.events.clone()),
            vec![(1, "change".into(), json!("#00FF00"))]
        );
        picker.update(vcx, |picker, cx| picker.finish(false, cx));
        vcx.run_until_parked();
        assert_eq!(
            view.read_with(vcx, |view, _| view.events.clone()),
            vec![
                (1, "change".into(), json!("#00FF00")),
                (1, "change".into(), json!("#FF0000")),
            ]
        );
        assert!(view.read_with(vcx, |view, _| view.colour.is_none()));
        runtime.close();
        actor.shutdown();
    }

    #[::core::prelude::v1::test]
    fn colour_popover_revalidates_binding_across_same_generation_rebuild() {
        let cx = &mut TestAppContext::single();
        let (actor, runtime) = runtime();
        let publication = colour_publication(false);
        let (view, vcx) = cx.add_window_view(|_, _cx| {
            PanelView::new(
                runtime.clone(),
                publication.clone(),
                pm_shell::scale().clone(),
                false,
            )
        });
        vcx.update(|window, cx| {
            view.update(cx, |view, cx| view.open_colour_in_window(1, window, cx));
        });
        assert!(view.read_with(vcx, |view, _| view.colour.is_some()));

        let mut unchanged = (*publication.surface).clone();
        unchanged
            .apply(Commit {
                base_revision: unchanged.revision(),
                ops: vec![Op::SetProps {
                    id: 1,
                    patch: Map::from_iter([("tabIndex".into(), json!(0))]),
                }],
            })
            .unwrap();
        vcx.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.install(
                    Publication {
                        panel: publication.panel.clone(),
                        generation: publication.generation,
                        surface: Arc::new(unchanged.clone()),
                    },
                    cx,
                );
            });
        });
        assert!(view.read_with(vcx, |view, _| view.colour.is_some()));

        let mut rebound = unchanged;
        rebound
            .apply(Commit {
                base_revision: rebound.revision(),
                ops: vec![Op::SetProps {
                    id: 1,
                    patch: Map::from_iter([("binding".into(), json!("other.colour"))]),
                }],
            })
            .unwrap();
        vcx.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.install(
                    Publication {
                        panel: publication.panel.clone(),
                        generation: publication.generation,
                        surface: Arc::new(rebound),
                    },
                    cx,
                );
            });
        });
        vcx.run_until_parked();
        assert!(view.read_with(vcx, |view, _| view.colour.is_none()));
        runtime.close();
        actor.shutdown();
    }

    #[::core::prelude::v1::test]
    fn colour_popover_binding_edit_uses_one_gesture_channel() {
        let cx = &mut TestAppContext::single();
        let (actor, runtime) = runtime();
        let (view, vcx) = cx.add_window_view(|_, _cx| {
            PanelView::new(
                runtime.clone(),
                colour_publication(false),
                pm_shell::scale().clone(),
                false,
            )
        });
        vcx.update(|window, cx| {
            view.update(cx, |view, cx| view.open_colour_in_window(1, window, cx));
        });
        let picker = view
            .read_with(vcx, |view, _| {
                view.colour.as_ref().map(|(_, slot)| slot.picker.clone())
            })
            .expect("colour popover");
        picker.update(vcx, |picker, cx| {
            picker.edit_rgba([0., 1., 0., 1.], cx);
            picker.edit_rgba([0., 0., 1., 1.], cx);
        });
        assert!(view.read_with(vcx, |view, _| view.colour_kernel_open));
        assert!(view.read_with(vcx, |view, _| view.events.is_empty()));
        picker.update(vcx, |picker, cx| picker.finish(true, cx));
        use std::time::{Duration, Instant};
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            vcx.run_until_parked();
            if view.read_with(vcx, |view, _| {
                !view.colour_kernel_open && view.colour.is_none()
            }) {
                break;
            }
            assert!(Instant::now() < deadline, "colour gesture did not settle");
            std::thread::sleep(Duration::from_millis(2));
        }
        runtime.close();
        actor.shutdown();
    }
    fn solid_project() -> String {
        r##"{"id":"colour-integration","name":"Colour integration","compId":"c","w":640,"h":360,"fps":30,"dur":3,"bg":"#000000","backgroundFill":{"type":"none","angle":0,"stops":[]},"colorDepth":16,"assets":{},"comps":{},"layers":[{"id":"l0","type":"solid","name":"Solid","from":0,"dur":3,"on":true,"lock":false,"p":{"opacity":{"v":100,"kf":[]},"position.x":{"v":0,"kf":[]},"position.y":{"v":0,"kf":[]},"anchor.x":{"v":0,"kf":[]},"anchor.y":{"v":0,"kf":[]},"scale.x":{"v":100,"kf":[]},"scale.y":{"v":100,"kf":[]},"rotation":{"v":0,"kf":[]}},"d":{"w":80,"h":40,"color":"#FF0000"},"fx":[]}]}"##
            .to_owned()
    }

    fn inspector_runtime() -> (
        pm_kernel::KernelActor,
        Arc<Builtins>,
        Publication,
        pm_kernel::KernelHandle,
    ) {
        use std::time::{Duration, Instant};
        let project = "colour-integration";
        let actor = pm_kernel::KernelActor::spawn(pm_kernel::KernelConfig::default());
        let kernel = actor.handle();
        kernel
            .open(
                project,
                pm_kernel::OpenSource::Untitled(pm_model::json::parse(&solid_project()).unwrap()),
            )
            .wait()
            .unwrap()
            .unwrap();
        kernel
            .call(
                project,
                pm_kernel::Request::new(
                    pm_kernel::Caller::native(),
                    pm_kernel::SelectionCall::Layers {
                        ids: vec!["l0".into()],
                        add: false,
                    },
                ),
            )
            .wait()
            .unwrap()
            .unwrap();
        let mut runtime = Builtins::new(kernel.clone(), project, || {}).unwrap();
        runtime.update_facts(json!({"time":0,"playing":false,"stage":[640.,360.]}));
        let mounted = runtime.mount("inspector").unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(result) = mounted.try_take() {
                result.expect("Properties mount");
                break;
            }
            assert!(Instant::now() < deadline, "Properties mount timed out");
            std::thread::sleep(Duration::from_millis(1));
        }
        let deadline = Instant::now() + Duration::from_secs(20);
        let publication = loop {
            let found = runtime.take_publications().into_iter().rev().find(|p| {
                p.surface.nodes().values().any(|n| {
                    n.props.get("data-pm-component") == Some(&json!("colour-well"))
                        && n.props.get("binding").and_then(Value::as_str).is_some()
                })
            });
            if let Some(publication) = found {
                break publication;
            }
            assert!(
                Instant::now() < deadline,
                "Properties never published a bound colour well"
            );
            std::thread::sleep(Duration::from_millis(5));
        };
        (actor, Arc::new(runtime), publication, kernel)
    }

    fn colour_well_id(publication: &Publication) -> Id {
        publication
            .surface
            .nodes()
            .values()
            .find(|n| {
                n.props.get("data-pm-component") == Some(&json!("colour-well"))
                    && n.props.get("binding").and_then(Value::as_str).is_some()
            })
            .expect("bound colour well")
            .id
    }

    fn finish_v8(
        ticket: pm_runtime_v8::Ticket<pm_runtime_v8::Evaluation>,
    ) -> pm_runtime_v8::Evaluation {
        use std::time::{Duration, Instant};
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(result) = ticket.try_take() {
                return result.expect("v4 worker execution");
            }
            assert!(Instant::now() < deadline, "v4 ticket timed out");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn open_panel_project() -> (pm_kernel::KernelActor, pm_kernel::KernelHandle) {
        let actor = pm_kernel::KernelActor::spawn(pm_kernel::KernelConfig::default());
        let kernel = actor.handle();
        kernel
            .open(
                "colour-integration",
                pm_kernel::OpenSource::Untitled(pm_model::json::parse(&solid_project()).unwrap()),
            )
            .wait()
            .unwrap()
            .unwrap();
        (actor, kernel)
    }

    fn wait_for_component(
        runtime: &Builtins,
        component: &str,
        label: &str,
    ) -> (Publication, Id, SharedString) {
        use std::time::{Duration, Instant};
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let found = runtime.take_publications().into_iter().rev().find_map(|p| {
                p.surface.nodes().values().find_map(|n| {
                    (n.props.get("data-pm-component") == Some(&json!(component))
                        && n.props.get("label") == Some(&json!(label)))
                    .then(|| {
                        (
                            p.clone(),
                            n.id,
                            SharedString::from(
                                n.props
                                    .get("binding")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_owned(),
                            ),
                        )
                    })
                })
            });
            if let Some(found) = found {
                return found;
            }
            assert!(
                Instant::now() < deadline,
                "panel never published {component} {label}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[::core::prelude::v1::test]
    fn linux_color_panel_mounts_and_a_wheel_gesture_writes_once_with_its_undo_label() {
        let (actor, kernel) = open_panel_project();
        kernel
            .call(
                "colour-integration",
                pm_kernel::Request::new(
                    pm_kernel::Caller::native(),
                    pm_kernel::SelectionCall::Layers {
                        ids: vec!["l0".into()],
                        add: false,
                    },
                ),
            )
            .wait()
            .unwrap()
            .unwrap();
        let mut runtime = Builtins::new(kernel.clone(), "colour-integration", || {}).unwrap();
        runtime.update_facts(json!({"time":0,"playing":false,"stage":[640.,360.]}));
        finish_v8(runtime.mount("color").unwrap());
        runtime.publish().into_iter().for_each(|(_, ticket)| {
            if let Ok(ticket) = ticket {
                finish_v8(ticket);
            }
        });
        let published = kernel.published("colour-integration").unwrap();
        let mut inspector =
            pm_panel_inspector::Inspector::new(published.clone(), Default::default());
        inspector.register_effect(
            pm_kernel::commands::effects::saved_builtin_definition(
                &published.snapshot.document,
                "colorWheels",
                None,
                0.,
                0.,
            )
            .unwrap(),
        );
        let add = inspector
            .add_effect_at(pm_kernel::Caller::native(), "l0", "colorWheels", 0.)
            .unwrap();
        kernel
            .call("colour-integration", add)
            .wait()
            .unwrap()
            .unwrap();
        runtime.publish().into_iter().for_each(|(_, ticket)| {
            if let Ok(ticket) = ticket {
                finish_v8(ticket);
            }
        });
        let runtime = Arc::new(runtime);
        let (publication, wheel, binding) =
            wait_for_component(&runtime, "color-wheel", "Lift colour");
        assert!(!binding.is_empty());
        let table = TokenTable::new(pm_shell::scale().clone());
        let prepared = Prepared::new(publication.surface.clone(), &table);
        assert!(matches!(
            prepared.node(wheel).map(|n| &n.kit),
            Some(Kit::Wheel { .. })
        ));
        for semantic in ["color:add:lut", "color:add:import-cdl", "color:cdl"] {
            let node = publication
                .surface
                .nodes()
                .values()
                .find(|node| node.props.get("id").and_then(Value::as_str) == Some(semantic))
                .unwrap_or_else(|| panic!("{semantic}"));
            assert!(
                prepared.node(node.id).is_some_and(|node| !node.disabled),
                "{semantic} must present LUT/CDL file actions as available on Linux"
            );
        }
        let add = publication
            .surface
            .nodes()
            .values()
            .find(|node| node.props.get("id").and_then(Value::as_str) == Some("color:add"))
            .expect("Add Grade button")
            .id;
        finish_v8(
            runtime
                .event(
                    "color",
                    publication.generation,
                    publication.surface.revision(),
                    add,
                    "click",
                    EventDetail::default(),
                )
                .unwrap(),
        );
        let menu = runtime
            .take_platform_requests()
            .into_iter()
            .find(|request| request.operation == "contextMenu")
            .expect("Add Grade menu request");
        for id in ["lut", "import-cdl"] {
            let row = menu
                .input
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == id)
                .unwrap_or_else(|| panic!("{id} menu row"));
            assert_ne!(row["disabled"], json!(true), "{row}");
        }
        let before = kernel
            .published("colour-integration")
            .unwrap()
            .history
            .entries;
        let cx = &mut TestAppContext::single();
        let (view, vcx) = cx.add_window_view(|_, _cx| {
            PanelView::new(
                runtime.clone(),
                publication.clone(),
                pm_shell::scale().clone(),
                false,
            )
        });
        view.update(vcx, |view, _| {
            view.grade_drawn.borrow_mut().insert(
                wheel,
                Bounds::new(point(px(0.), px(0.)), size(px(160.), px(160.))),
            );
        });
        let at = point(px(70.), px(70.));
        view.update(vcx, |view, cx| {
            view.grade_press(
                wheel,
                &MouseDownEvent {
                    button: MouseButton::Left,
                    position: at,
                    modifiers: Modifiers::none(),
                    click_count: 1,
                    first_mouse: false,
                },
                cx,
            );
        });
        for step in [1., 2.] {
            view.update(vcx, |view, cx| {
                view.grade_move(
                    &MouseMoveEvent {
                        position: at + point(px(15. * step), px(-5. * step)),
                        pressed_button: Some(MouseButton::Left),
                        modifiers: Modifiers::none(),
                    },
                    cx,
                );
            });
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            vcx.run_until_parked();
            let drained =
                view.read_with(vcx, |view, _| !view.scrub_busy && view.scrub_ops.is_empty());
            if drained {
                break;
            }
            assert!(Instant::now() < deadline, "wheel scrub queue did not drain");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            kernel
                .published("colour-integration")
                .unwrap()
                .history
                .entries,
            before,
            "the drag must not commit before release, even after its queue drains"
        );
        assert!(
            view.read_with(vcx, |view, _| view.grade_drag.is_some()),
            "the wheel gesture closed while its drag was still active"
        );
        view.update(vcx, |view, cx| view.grade_release(cx));
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            vcx.run_until_parked();
            if kernel
                .published("colour-integration")
                .unwrap()
                .history
                .entries
                == before + 1
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "wheel gesture did not settle as one undo step"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        let published = kernel.published("colour-integration").unwrap();
        assert_eq!(published.history.undo_label.as_deref(), Some("Lift"));
        let root = published.snapshot.root().unwrap();
        let at = pm_kernel::model::find_layer(root, "l0").unwrap();
        let layer: Value = serde_json::from_str(&pm_model::json::to_canonical_string(
            &pm_kernel::model::layer_at(root, &at).unwrap().to_value(),
        ))
        .unwrap();
        let wheels = layer["fx"]
            .as_array()
            .unwrap()
            .iter()
            .find(|effect| effect["type"] == "colorWheels")
            .cloned()
            .expect("Color Wheels");
        assert!(
            ["liftRed", "liftGreen", "liftBlue"]
                .into_iter()
                .any(|key| wheels["p"][key]["v"].as_f64().unwrap_or(0.) != 0.),
            "wheel gesture wrote no lift channels: {wheels}"
        );
        runtime.close();
        actor.shutdown();
    }

    #[::core::prelude::v1::test]
    fn linux_easing_panel_mounts_and_easy_ease_writes_selected_keys() {
        let (actor, kernel) = open_panel_project();
        for (id, time, value) in [("k0", 0., 0.), ("k1", 1., 100.)] {
            kernel
                .call(
                    "colour-integration",
                    pm_kernel::Request::new(
                        pm_kernel::Caller::native(),
                        pm_kernel::Call::Transact {
                            label: None,
                            expected_revision: None,
                            body: pm_kernel::WriteBody::Commands(vec![
                                pm_kernel::KeyframeCommand::Add {
                                    layer_id: "l0".into(),
                                    channel: "opacity".into(),
                                    time,
                                    key_id: id.into(),
                                    value: Some(pm_model::Value::from(value)),
                                }
                                .into(),
                            ]),
                        },
                    ),
                )
                .wait()
                .unwrap()
                .unwrap();
        }
        kernel
            .call(
                "colour-integration",
                pm_kernel::Request::new(
                    pm_kernel::Caller::native(),
                    pm_kernel::SelectionCall::Keys(vec!["k0".into()]),
                ),
            )
            .wait()
            .unwrap()
            .unwrap();
        let mut runtime = Builtins::new(kernel.clone(), "colour-integration", || {}).unwrap();
        runtime.update_facts(json!({"time":0,"playing":false,"stage":[640.,360.]}));
        finish_v8(runtime.mount("easing").unwrap());
        let (publication, curve, _) = wait_for_component(&runtime, "ease-curve", "Easing curve");
        let table = TokenTable::new(pm_shell::scale().clone());
        let prepared = Prepared::new(publication.surface.clone(), &table);
        assert!(matches!(
            prepared.node(curve).map(|n| &n.kit),
            Some(Kit::Ease { .. })
        ));
        let easy = publication
            .surface
            .nodes()
            .values()
            .find(|node| node.props.get("id").and_then(Value::as_str) == Some("easing:easy"))
            .expect("Easy Ease button")
            .id;
        let before = kernel
            .published("colour-integration")
            .unwrap()
            .history
            .entries;
        finish_v8(
            runtime
                .event(
                    "easing",
                    publication.generation,
                    publication.surface.revision(),
                    easy,
                    "click",
                    EventDetail::default(),
                )
                .unwrap(),
        );
        for (_, ticket) in runtime.publish() {
            if let Ok(ticket) = ticket {
                finish_v8(ticket);
            }
        }
        let published = kernel.published("colour-integration").unwrap();
        assert_eq!(published.history.entries, before + 1);
        assert_eq!(
            published.history.undo_label.as_deref(),
            Some("Adjust easing")
        );
        let index = pm_panel_timeline::TimelineIndex::from_snapshot(&published.snapshot);
        let key: Value = serde_json::from_str(&pm_model::json::to_canonical_string(
            &index.key("k0").unwrap().2.stored.to_value(),
        ))
        .unwrap();
        assert_eq!(key["outInterp"], json!("bezier"), "{key}");
        assert!(
            (key["outEase"]["influence"].as_f64().unwrap() - 100. / 3.).abs() < 1e-9,
            "{key}"
        );
        assert_eq!(key["outEase"]["speed"].as_f64().unwrap(), 0., "{key}");
        runtime.close();
        actor.shutdown();
    }

    #[::core::prelude::v1::test]
    fn linux_easing_curve_control_previews_input_and_commits_once() {
        let (actor, kernel) = open_panel_project();
        for (id, time, value) in [("k0", 0., 0.), ("k1", 1., 100.)] {
            kernel
                .call(
                    "colour-integration",
                    pm_kernel::Request::new(
                        pm_kernel::Caller::native(),
                        pm_kernel::Call::Transact {
                            label: None,
                            expected_revision: None,
                            body: pm_kernel::WriteBody::Commands(vec![
                                pm_kernel::KeyframeCommand::Add {
                                    layer_id: "l0".into(),
                                    channel: "opacity".into(),
                                    time,
                                    key_id: id.into(),
                                    value: Some(pm_model::Value::from(value)),
                                }
                                .into(),
                            ]),
                        },
                    ),
                )
                .wait()
                .unwrap()
                .unwrap();
        }
        kernel
            .call(
                "colour-integration",
                pm_kernel::Request::new(
                    pm_kernel::Caller::native(),
                    pm_kernel::SelectionCall::Keys(vec!["k0".into()]),
                ),
            )
            .wait()
            .unwrap()
            .unwrap();
        let mut runtime = Builtins::new(kernel.clone(), "colour-integration", || {}).unwrap();
        runtime.update_facts(json!({"time":0,"playing":false,"stage":[640.,360.]}));
        finish_v8(runtime.mount("easing").unwrap());
        let runtime = Arc::new(runtime);
        let (publication, curve, _) = wait_for_component(&runtime, "ease-curve", "Easing curve");
        let raw = publication.surface.node(curve).unwrap();
        let initial: [f64; 4] = serde_json::from_value(raw.props["value"].clone()).unwrap();
        let before = kernel
            .published("colour-integration")
            .unwrap()
            .history
            .entries;
        let cx = &mut TestAppContext::single();
        let (view, vcx) = cx.add_window_view(|_, _cx| {
            PanelView::new(
                runtime.clone(),
                publication.clone(),
                pm_shell::scale().clone(),
                false,
            )
        });
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(200.), px(200.)));
        view.update(vcx, |view, _| {
            view.grade_drawn.borrow_mut().insert(curve, bounds);
        });
        let tokens = pm_shell::scale().clone();
        let graph = ease_graph(bounds, ease::range(&initial), &tokens);
        let at = graph.to_point((initial[0], initial[1]));
        let end = at + point(px(40.), px(-20.));
        let here = graph.to_value(end);
        let pressed = graph.to_value(at);
        let expected = ease::place(
            (
                initial[0] + here.0 - pressed.0,
                initial[1] + here.1 - pressed.1,
            ),
            (graph.min, graph.max),
            false,
        )
        .0 * 100.;
        view.update(vcx, |view, cx| {
            view.grade_press(
                curve,
                &MouseDownEvent {
                    button: MouseButton::Left,
                    position: at,
                    modifiers: Modifiers::none(),
                    click_count: 1,
                    first_mouse: false,
                },
                cx,
            );
            view.grade_move(
                &MouseMoveEvent {
                    position: at + point(px(20.), px(-10.)),
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Modifiers::none(),
                },
                cx,
            );
            assert!(view.cancel_grade(cx));
        });
        assert_eq!(
            kernel
                .published("colour-integration")
                .unwrap()
                .history
                .entries,
            before,
            "a cancelled easing drag changed the document"
        );
        assert!(
            !view
                .read_with(vcx, |view, _| view.events.clone())
                .iter()
                .any(|(_, event, _)| event == "change"),
            "a cancelled easing drag committed"
        );
        view.update(vcx, |view, cx| {
            view.grade_drawn.borrow_mut().insert(curve, bounds);
            view.grade_press(
                curve,
                &MouseDownEvent {
                    button: MouseButton::Left,
                    position: at,
                    modifiers: Modifiers::none(),
                    click_count: 1,
                    first_mouse: false,
                },
                cx,
            );
        });
        for step in [1., 2.] {
            view.update(vcx, |view, cx| {
                view.grade_move(
                    &MouseMoveEvent {
                        position: at + point(px(20. * step), px(-10. * step)),
                        pressed_button: Some(MouseButton::Left),
                        modifiers: Modifiers::none(),
                    },
                    cx,
                );
            });
        }
        let preview = view.read_with(vcx, |view, _| view.events.clone());
        assert!(
            preview
                .iter()
                .filter(|(_, event, _)| event == "input")
                .count()
                >= 2,
            "handle did not preview input events: {preview:?}"
        );
        assert!(
            !preview.iter().any(|(_, event, _)| event == "change"),
            "preview committed early: {preview:?}"
        );
        assert_eq!(
            kernel
                .published("colour-integration")
                .unwrap()
                .history
                .entries,
            before,
            "the handle must not commit before release"
        );
        view.update(vcx, |view, cx| view.grade_release(cx));
        assert_eq!(
            view.read_with(vcx, |view, _| view.events.clone())
                .iter()
                .filter(|(_, event, _)| event == "change")
                .count(),
            1
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            vcx.run_until_parked();
            if kernel
                .published("colour-integration")
                .unwrap()
                .history
                .entries
                == before + 1
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "easing handle did not settle as one undo step"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        let published = kernel.published("colour-integration").unwrap();
        assert_eq!(
            published.history.undo_label.as_deref(),
            Some("Adjust easing")
        );
        let index = pm_panel_timeline::TimelineIndex::from_snapshot(&published.snapshot);
        let key: Value = serde_json::from_str(&pm_model::json::to_canonical_string(
            &index.key("k0").unwrap().2.stored.to_value(),
        ))
        .unwrap();
        assert_eq!(key["outInterp"], json!("bezier"), "{key}");
        assert!(
            (key["outEase"]["influence"].as_f64().unwrap() - expected).abs() < 1e-8,
            "influence {expected}: {key}"
        );
        runtime.close();
        actor.shutdown();
    }

    #[::core::prelude::v1::test]
    fn colour_popover_kernel_gesture_commits_once_and_cancel_restores() {
        use std::time::{Duration, Instant};
        let cx = &mut TestAppContext::single();
        let (actor, runtime, publication, kernel) = inspector_runtime();
        let well = colour_well_id(&publication);
        let (view, vcx) = cx.add_window_view(|_, _cx| {
            PanelView::new(
                runtime.clone(),
                publication,
                pm_shell::scale().clone(),
                false,
            )
        });
        vcx.update(|window, cx| {
            view.update(cx, |view, cx| view.open_colour_in_window(well, window, cx));
        });
        let picker = view
            .read_with(vcx, |view, _| {
                view.colour.as_ref().map(|(_, slot)| slot.picker.clone())
            })
            .expect("colour popover");
        let before = kernel
            .published("colour-integration")
            .unwrap()
            .history
            .entries;
        picker.update(vcx, |picker, cx| {
            picker.edit_rgba([0., 1., 0., 1.], cx);
            picker.edit_rgba([0., 0., 1., 0.5], cx);
        });
        picker.update(vcx, |picker, cx| picker.finish(true, cx));
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            vcx.run_until_parked();
            if kernel
                .published("colour-integration")
                .unwrap()
                .history
                .entries
                == before + 1
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "colour gesture did not commit as one undo step"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        let committed = kernel
            .published("colour-integration")
            .unwrap()
            .snapshot
            .root()
            .unwrap()
            .to_value();

        vcx.update(|window, cx| {
            view.update(cx, |view, cx| view.open_colour_in_window(well, window, cx));
        });
        let picker = view
            .read_with(vcx, |view, _| {
                view.colour.as_ref().map(|(_, slot)| slot.picker.clone())
            })
            .expect("reopened colour popover");
        picker.update(vcx, |picker, cx| {
            picker.edit_rgba([1., 1., 0., 1.], cx);
            picker.finish(false, cx);
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            vcx.run_until_parked();
            let published = kernel.published("colour-integration").unwrap();
            if published.snapshot.root().unwrap().to_value() == committed {
                assert_eq!(published.history.entries, before + 1);
                break;
            }
            assert!(
                Instant::now() < deadline,
                "colour cancellation did not restore the committed value"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        runtime.close();
        actor.shutdown();
    }

    #[::core::prelude::v1::test]
    fn colour_popover_cancel_then_immediate_drag_serializes_independent_gestures() {
        use std::time::{Duration, Instant};
        let cx = &mut TestAppContext::single();
        let (actor, runtime, publication, kernel) = inspector_runtime();
        let well = colour_well_id(&publication);
        let (view, vcx) = cx.add_window_view(|_, _cx| {
            PanelView::new(
                runtime.clone(),
                publication,
                pm_shell::scale().clone(),
                false,
            )
        });
        vcx.update(|window, cx| {
            view.update(cx, |view, cx| view.open_colour_in_window(well, window, cx));
        });
        let picker = view
            .read_with(vcx, |view, _| {
                view.colour.as_ref().map(|(_, slot)| slot.picker.clone())
            })
            .expect("colour popover");
        let before = kernel
            .published("colour-integration")
            .unwrap()
            .history
            .entries;
        picker.update(vcx, |picker, cx| {
            picker.edit_rgba([0., 1., 0., 1.], cx);
            picker.cancel_active_edit_for_test(cx);
            picker.edit_rgba([0., 0., 1., 1.], cx);
            picker.finish(true, cx);
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            vcx.run_until_parked();
            let published = kernel.published("colour-integration").unwrap();
            let text = format!("{:?}", published.snapshot.root().unwrap().to_value());
            if published.history.entries == before + 1 {
                assert!(text.contains("#0000FF") || text.contains("#0000ff"));
                break;
            }
            assert!(
                Instant::now() < deadline,
                "cancelled gesture overtook the immediate committed drag"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        runtime.close();
        actor.shutdown();
    }

    #[::core::prelude::v1::test]
    fn an_older_colour_finish_does_not_close_a_queued_colour_gesture() {
        let mut ops = VecDeque::new();
        assert!(!queued_colour_begin(&ops));
        ops.push_back(ScrubOp::Begin(None, ScrubOwner::Number));
        assert!(!queued_colour_begin(&ops));
        ops.push_back(ScrubOp::Begin(None, ScrubOwner::Colour));
        assert!(queued_colour_begin(&ops));
    }

    #[::core::prelude::v1::test]
    fn a_file_drop_carries_paths_under_the_key_the_project_panel_reads() {
        let detail = file_drop(&["/a b/clip.mov".into(), "/c.png".into()], true);
        assert_eq!(detail.alt_key, Some(true));
        let drag = detail.drag.unwrap();
        assert_eq!(drag.types, ["public.file-url"]);
        assert_eq!(
            drag.data["public.file-url"],
            json!(["/a b/clip.mov", "/c.png"])
        );
    }
}
