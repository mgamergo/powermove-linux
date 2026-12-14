use crate::{Automation, Error, Result, json_value, model};
use pm_model::{Node, NodeKind};
use serde_json::{Value, json};
fn count(a: &Value, k: &str, default: usize) -> usize {
    a[k].as_u64().map(|n| n as usize).unwrap_or(default)
}
fn round(n: f64) -> f64 {
    (n * 1000.).round() / 1000.
}
pub fn properties(layer: &Value) -> Vec<(String, Value)> {
    fn collect(v: &Value, prefix: &str, out: &mut Vec<(String, Value)>) {
        if let Some(o) = v.as_object() {
            for (k, v) in o {
                if v.get("kf").is_some() {
                    out.push((format!("{prefix}{k}"), v.clone()));
                }
            }
        }
    }
    let mut out = vec![];
    collect(&layer["p"], "", &mut out);
    collect(&layer["d"], "c.", &mut out);
    for k in ["blend", "mblur", "matteMode"] {
        if layer[k].get("kf").is_some() {
            out.push((format!("l.{k}"), layer[k].clone()));
        }
    }
    if let Some(a) = layer["fx"].as_array() {
        for fx in a {
            if fx["on"].get("kf").is_some() {
                out.push((
                    format!("{}.$enabled", fx["id"].as_str().unwrap_or("")),
                    fx["on"].clone(),
                ));
            }
            collect(
                &fx["p"],
                &format!("{}.", fx["id"].as_str().unwrap_or("")),
                &mut out,
            );
        }
    }
    out
}
fn at_path<'a>(root: &'a Value, path: &Value) -> Option<&'a Value> {
    let mut v = root;
    for p in path.as_array()? {
        v = if let Some(k) = p.as_str() {
            v.get(k)?
        } else {
            v.get(p.as_u64()? as usize)?
        };
    }
    Some(v)
}

pub(crate) fn session_summary(view: &crate::automation::ProjectView) -> Result<Value> {
    use pm_kernel::model::layers_of;

    // Budget for JSON embedded in MCP text, where quotes and escapes cost twice.
    fn fits(budget: &mut usize, value: &Value) -> bool {
        let cost = json!(value.to_string()).to_string().len() + 4;
        if cost > *budget {
            return false;
        }
        *budget -= cost;
        true
    }
    fn name(node: Option<&Node>) -> String {
        node.and_then(Node::as_str)
            .unwrap_or("")
            .chars()
            .take(100)
            .collect()
    }
    fn ids(ids: &[String], budget: &mut usize) -> Vec<Value> {
        ids.iter()
            .take(100)
            .map(|id| json!(id))
            .take_while(|id| fits(budget, id))
            .collect()
    }
    let root = view
        .snapshot
        .root()
        .ok_or_else(|| Error::invalid("Missing document"))?;
    let open = view.snapshot.render_comp();
    let comps = match root.get("comps").map(Node::kind) {
        Some(NodeKind::Object(comps)) if !comps.is_empty() => Some(comps),
        _ => None,
    };
    let composition_count = comps.map_or(1, |c| c.len());
    let rows: Box<dyn Iterator<Item = (&str, &Node)>> =
        match comps {
            Some(comps) => Box::new(
                comps
                    .get(open.as_bytes())
                    .map(|c| (open.as_str(), c))
                    .into_iter()
                    .chain(comps.iter().filter_map(|(id, c)| {
                        id.as_str().filter(|id| *id != open).map(|id| (id, c))
                    })),
            ),
            None => Box::new(std::iter::once((open.as_str(), root))),
        };
    let mut selection_budget = 3_000;
    let selection_layers = ids(view.selection.layers(), &mut selection_budget);
    let selection_keys = ids(view.selection.keys(), &mut selection_budget);
    let mut budget = 11_000;
    let mut compositions = Vec::new();
    for (id, comp) in rows.take(64) {
        let count = layers_of(comp).count();
        let number = |key| match comp.get(key).map(Node::kind) {
            Some(NodeKind::Number(number)) => Some(*number),
            _ => None,
        };
        let mut row = json!({
            "id":id,"name":name(if comps.is_none() { comp.get("compName").or_else(|| comp.get("name")) } else { comp.get("name") }),
            "width":number("w"),"height":number("h"),"fps":number("fps"),"duration":number("dur"),
            "open":id==open,"layerCount":count,"layers":[]
        });
        if !fits(&mut budget, &row) {
            break;
        }
        // Leave room for other compositions, even if this one's names are long.
        let mut layer_budget = budget.min(10_000 / composition_count.min(64));
        let mut layers = Vec::new();
        for layer in layers_of(comp).take(24) {
            let layer = json!({"id":layer.get("id").and_then(Node::as_str),
                "name":name(layer.get("name")),"type":layer.get("type").and_then(Node::as_str)});
            if !fits(&mut layer_budget, &layer) || !fits(&mut budget, &layer) {
                break;
            }
            layers.push(layer);
        }
        row["layers"] = json!(layers);
        compositions.push(row);
    }
    let channel = view
        .selection
        .channel()
        .map(|c| json!(c))
        .filter(|c| fits(&mut selection_budget, c));
    let media_count = match root.get("assets").map(Node::kind) {
        Some(NodeKind::Object(assets)) => assets.len(),
        _ => 0,
    };
    Ok(json!({
        "compositions":compositions,"compositionCount":composition_count,
        "selection":{"layers":selection_layers,"keys":selection_keys,"chan":channel,
            "layerCount":view.selection.layers().len(),"keyCount":view.selection.keys().len()},
        "mediaCount":media_count
    }))
}

/// The open composition's id and name (a project without compositions is
/// its own).
pub fn open_composition(host: &Automation, id: &str) -> Result<(String, String)> {
    let view = host.original_view(id)?;
    open_composition_from_snapshot(&view.snapshot, id)
}
pub(crate) fn open_composition_from_snapshot(
    snapshot: &pm_kernel::Snapshot,
    id: &str,
) -> Result<(String, String)> {
    let root = snapshot
        .root()
        .ok_or_else(|| Error::invalid("Missing document"))?;
    let text = |node: Option<&Node>| node_str(node).map(str::to_owned);
    let open = text(root.get("compId"));
    let name = open
        .as_deref()
        .and_then(|comp| root.get("comps").and_then(|comps| comps.get(comp)))
        .and_then(|comp| text(comp.get("name")))
        .or_else(|| text(root.get("compName")))
        .or_else(|| text(root.get("name")))
        .unwrap_or_default();
    Ok((open.unwrap_or_else(|| id.to_owned()), name))
}
/// What a read says when the open composition is not the one at the last
/// read: the person opened another (or a command did). Reads and edits
/// without a compositionId follow the open composition.
pub fn composition_change(
    seen: Option<&(String, String)>,
    now: &(String, String),
) -> Option<Value> {
    let (was, was_name) = seen.filter(|seen| seen.0 != now.0)?;
    let (id, name) = now;
    Some(
        json!({"from":{"id":was,"name":was_name},"to":{"id":id,"name":name},
        "message":format!("The open composition is now “{name}” ({id}); at your last read it was “{was_name}” ({was}). The person opened it (or a command did): nothing was lost, and “{was_name}” is unchanged. Reads and edits without a compositionId now target “{name}”; pass compositionId \"{was}\" (pm.compositions.with in a script) to keep working in “{was_name}”.")}),
    )
}

fn node_str(n: Option<&Node>) -> Option<&str> {
    n.and_then(Node::as_str)
}
fn node_num(n: Option<&Node>) -> Option<f64> {
    n.and_then(Node::as_f64)
}
fn node_json(n: Option<&Node>) -> Value {
    n.map_or(Value::Null, |node| json_value(&node.to_value()))
}
fn comp_summary(id: &str, c: &Node, open: Option<&str>) -> Value {
    let layer_count = pm_kernel::model::layers_of(c).count();
    json!({
        "id": id,
        "name": node_json(c.get("name")),
        "width": node_json(c.get("w")),
        "height": node_json(c.get("h")),
        "fps": node_json(c.get("fps")),
        "duration": node_json(c.get("dur")),
        "layerCount": layer_count,
        "open": Some(id) == open,
    })
}
fn assets_from_root(root: &Node) -> Vec<&Node> {
    use pm_kernel::asset_order::{FIELD, arrange};
    let Some(NodeKind::Object(assets)) = root.get("assets").map(Node::kind) else {
        return Vec::new();
    };
    let order = root.get(FIELD);
    let keys: Vec<pm_model::JsString> = assets
        .keys()
        .filter_map(|k| k.as_str().map(pm_model::JsString::from))
        .collect();
    arrange(keys, &|id| {
        node_num(order.and_then(|o| o.get(id.as_str()?)))
    })
    .into_iter()
    .filter_map(|id| assets.get(id.as_str()?.as_bytes()))
    .collect()
}

pub fn project_state(host: &Automation, id: &str, a: &Value) -> Result<Value> {
    project_state_at(host, id, a, host.selection(id)?, host.playhead(id))
}
pub(crate) fn compositions_summary(root: &Node) -> Vec<Value> {
    let open = node_str(root.get("compId"));
    let mut compositions = match root.get("comps").map(Node::kind) {
        Some(NodeKind::Object(comps)) if !comps.is_empty() => comps
            .iter()
            .filter_map(|(cid, c)| cid.as_str().map(|cid| comp_summary(cid, c, open)))
            .collect::<Vec<_>>(),
        _ => Vec::new(),
    };
    if compositions.is_empty() {
        let cid = node_str(root.get("id")).unwrap_or("");
        compositions.push(comp_summary(cid, root, Some(cid)));
    }
    compositions
}
pub(crate) fn project_state_from_snapshot(
    snapshot: &pm_kernel::Snapshot,
    compositions: Vec<Value>,
    media_registry: Option<&dyn crate::media::MediaRegistry>,
    id: &str,
    a: &Value,
    selection: Value,
    time: f64,
    revision: u64,
) -> Result<Value> {
    let target = snapshot.render_comp();
    let mut result = project_state_from_document(&snapshot.document, selection, time, revision, a)?;
    if a.get("compositionId").is_some() {
        result["composition"]["id"] = json!(target);
        if let Some(comp) = compositions.iter().find(|c| c["id"] == target) {
            result["composition"]["name"] = comp["name"].clone();
        }
    }
    result["compositions"] = json!(compositions);
    if let Some(registry) = media_registry
        && let Some(assets) = result["mediaAssets"].as_array_mut()
    {
        for asset in assets {
            let state = registry.state(id, asset["id"].as_str().unwrap_or(""));
            asset["available"] = json!(state.available);
            asset["hasAudio"] = json!(state.has_audio);
            if let Some(duration) = state.duration {
                asset["duration"] = json!(duration);
            }
        }
    }
    Ok(result)
}
pub fn project_state_at(
    host: &Automation,
    id: &str,
    a: &Value,
    selection: Value,
    time: f64,
) -> Result<Value> {
    let original = host.original_view(id)?;
    let orig_root = original
        .snapshot
        .root()
        .ok_or_else(|| Error::invalid("Missing document"))?;
    let compositions = compositions_summary(orig_root);
    let view = if host.composition.is_some() {
        host.view(id)?
    } else {
        original
    };
    project_state_from_snapshot(
        &view.snapshot,
        compositions,
        host.media_registry.as_deref(),
        id,
        a,
        selection,
        time,
        view.revision,
    )
}
/// Shared frozen digest for an immutable actor publication.
pub fn project_state_from_document(
    document: &pm_model::Document,
    selection: Value,
    time: f64,
    revision: u64,
    a: &Value,
) -> Result<Value> {
    let root = document
        .root()
        .ok_or_else(|| Error::invalid("Missing document"))?;
    let comp_id = pm_kernel::model::open_comp_id(root);
    let comp = comp_id
        .clone()
        .unwrap_or_else(|| format!("@root:{}", node_str(root.get("id")).unwrap_or("")));
    let comp_node = pm_kernel::model::comp_node(root, comp_id.as_deref())
        .ok_or_else(|| Error::invalid("Missing layers"))?;
    let layers = comp_node
        .get("layers")
        .and_then(Node::as_array)
        .unwrap_or_default();
    let total_layers = layers.len();
    let index_only = a["indexOnly"] == true;
    let offset = count(a, "layerOffset", 0);
    let layer_ids = a["layerIds"]
        .as_array()
        .map(|ids| ids.iter().filter_map(Value::as_str).collect::<Vec<_>>());
    let limit = count(
        a,
        "layerLimit",
        layer_ids
            .as_ref()
            .map_or(if index_only { 100 } else { 12 }, |ids| ids.len().max(1)),
    )
    .clamp(
        1,
        if index_only || layer_ids.is_some() {
            200
        } else {
            50
        },
    );
    let search = a["layerSearch"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let single_id = a.get("layerId").map(Value::as_str);
    let ids = layer_ids.map(|ids| ids.into_iter().collect::<std::collections::HashSet<_>>());
    let mut matching_count = total_layers;
    let mut page_layers = Vec::with_capacity(limit);
    if single_id.is_none() && ids.is_none() && search.is_empty() {
        page_layers.extend(layers.iter().enumerate().skip(offset).take(limit));
    } else {
        matching_count = 0;
        for (index, layer) in layers.iter().enumerate() {
            let lid = node_str(layer.get("id"));
            if single_id.is_some_and(|id| id.is_none() || lid != id)
                || ids
                    .as_ref()
                    .is_some_and(|ids| lid.is_none_or(|id| !ids.contains(id)))
            {
                continue;
            }
            if !search.is_empty()
                && ![node_str(layer.get("name")), lid]
                    .into_iter()
                    .flatten()
                    .any(|s| s.to_lowercase().contains(&search))
            {
                continue;
            }
            if matching_count >= offset && page_layers.len() < limit {
                page_layers.push((index, layer));
            }
            matching_count += 1;
        }
    }
    let prop_offset = count(a, "propertyOffset", 0);
    let prop_limit = count(a, "propertyLimit", 100).max(1);
    let key_offset = count(a, "keyframeOffset", 0);
    let key_limit = count(a, "keyframeLimit", 8);
    let mut queries = None;
    let mut page = Vec::with_capacity(page_layers.len());
    for (index, layer) in page_layers {
        let field = |key: &str| node_json(layer.get(key));
        let mut item = json!({
            "index":index, "id":field("id"), "name":field("name"), "type":field("type"),
            "from":field("from"), "duration":field("dur"), "visible":field("on"),
            "locked":field("lock"), "parent":field("parent"), "group":field("group").as_str(),
            "blend":field("blend"), "motionBlur":field("mblur"), "color":field("color")
        });
        if let Some(label) = layer.get("labelColor") {
            item["labelColor"] = node_json(Some(label));
        }
        for (edge, key) in [("in", "transitionIn"), ("out", "transitionOut")] {
            if let Some(t) = layer
                .get(key)
                .filter(|n| matches!(n.kind(), NodeKind::Object(_)))
            {
                item["transitions"][edge] = node_json(Some(t));
            }
        }
        if !index_only {
            let queries =
                queries.get_or_insert_with(|| pm_kernel::queries::QueryContext::new(document));
            let l = node_json(Some(layer));
            let entries = json_value(
                &queries
                    .query(&model(
                        &json!({"op":"allProps","comp":comp,"open":comp,"layer":index,"t":time}),
                    ))
                    .map_err(Error::kernel)?,
            );
            let entries = entries
                .as_array()
                .ok_or_else(|| Error::invalid("Invalid property query result"))?;
            let mut props = vec![];
            for entry in entries.iter().skip(prop_offset).take(prop_limit) {
                let key = entry["key"].as_str().unwrap_or("");
                let prop = entry["path"]
                    .get("value")
                    .or_else(|| at_path(&l, &entry["path"]))
                    .unwrap_or(&Value::Null);
                let keys = prop["kf"].as_array().map(Vec::as_slice).unwrap_or_default();
                let static_prop = prop.is_object()
                    && keys.is_empty()
                    && prop
                        .get("expr")
                        .is_none_or(|e| e.is_null() || e == false || e == "")
                    && prop
                        .get("legacyVertices")
                        .is_none_or(|v| v.is_null() || v == false)
                    && prop
                        .get("legacyShape")
                        .is_none_or(|v| v.is_null() || v == false);
                let value = if static_prop {
                    prop.get("v").cloned().unwrap_or(Value::Null)
                } else {
                    let request = json!({
                        "op":"evP", "comp":comp, "open":comp, "layer":index,
                        "t":time, "key":key, "prop":prop
                    });
                    json_value(&queries.query(&model(&request)).map_err(Error::kernel)?)
                };
                let from = l["from"].as_f64().unwrap_or(0.);
                let frames = keys
                    .iter()
                    .skip(key_offset)
                    .take(key_limit)
                    .map(|k| {
                        let t = k["t"].as_f64().unwrap_or(0.);
                        json!({
                            "time":round(t), "compositionTime":round(from + t),
                            "value":k["v"], "hold":k["hold"] == true
                        })
                    })
                    .collect::<Vec<_>>();
                let next = key_offset.saturating_add(key_limit);
                let locked = |path: &str| {
                    l["locked_intent"]
                        .get(path)
                        .is_some_and(|v| !v.is_null() && v != false)
                };
                props.push(json!({
                    "path":key, "value":value, "keyframeCount":keys.len(),
                    "nextKeyframeOffset": (key_limit > 0 && next < keys.len()).then_some(next),
                    "keyframes":frames, "expression":prop["expr"].as_str().filter(|s| !s.is_empty()),
                    "handEdited":locked(key) || key.split_once('.').is_some_and(|(root, _)| locked(root))
                }));
            }
            item["content"] = if l["type"] == "captions" {
                caption_digest(&l, a)
            } else {
                l.get("d").cloned().unwrap_or(json!({}))
            };
            item["masks"] = Value::Array(l["masks"].as_array().into_iter().flatten().map(|m| {
                json!({
                    "id":m["id"], "name":m["name"], "shape":m["shape"], "mode":m["mode"],
                    "on":m["on"], "inverted":m["inverted"]==true, "hasPath":!m["path"].is_null(),
                    "vertices":m["path"]["vertices"].as_array().map_or(0,Vec::len)
                })
            }).collect());
            item["propertyCount"] = json!(entries.len());
            let next = prop_offset.saturating_add(prop_limit);
            item["nextPropertyOffset"] = json!((next < entries.len()).then_some(next));
            item["properties"] = Value::Array(props);
            item["effects"] = Value::Array(
                l["fx"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|fx| json!({"id":fx["id"],"type":fx["type"],"enabled":fx["on"]}))
                    .collect(),
            );
            // The audio chain, when there is one; its parameter values are
            // in `properties` (`<effect id>.<key>`).
            if let Some(role) = l["audioRole"].as_str() {
                item["audioRole"] = json!(role);
            }
            if let Some(chain) = l["audioFx"].as_array().filter(|c| !c.is_empty()) {
                item["audioEffects"] = Value::Array(
                    chain
                        .iter()
                        .map(|fx| json!({"id":fx["id"],"type":fx["type"],"enabled":fx["on"],"inputs":fx.get("inputs").cloned().unwrap_or(json!({}))}))
                        .collect::<Vec<_>>()
                );
            }
            item["textLayout"] = Value::Null; // fonts/layout host is a pending engine integration.
        }
        page.push(item);
    }
    let ordered_assets = if index_only {
        Vec::new()
    } else {
        assets_from_root(root)
    };
    let media: Vec<Value> = ordered_assets
        .iter()
        .filter(|a| matches!(node_str(a.get("kind")), Some("video" | "audio")))
        .map(|a| {
            let mut v = json!({
                "id": node_json(a.get("id")),
                "name": node_json(a.get("name")),
                "kind": node_json(a.get("kind")),
                "duration": node_json(a.get("dur")),
                "available": false,
                "hasAudio": false
            });
            for k in ["w", "h"] {
                if let Some(n) = a.get(k) {
                    v[if k == "w" { "width" } else { "height" }] = node_json(Some(n));
                }
            }
            v
        })
        .collect();
    let models: Vec<Value> = ordered_assets
        .iter()
        .filter(|a| matches!(node_str(a.get("kind")), Some("model" | "image")))
        .map(|a| {
            let mut o = json!({
                "id": node_json(a.get("id")),
                "name": node_json(a.get("name")),
                "kind": node_json(a.get("kind")),
            });
            if let Some(f) = a.get("format") {
                o["format"] = node_json(Some(f));
            }
            o
        })
        .collect();
    let proj_id = node_json(root.get("id"));
    let proj_name = node_json(root.get("name"));
    let comp_name_val = comp_node
        .get("name")
        .or_else(|| root.get("compName"))
        .or_else(|| root.get("name"));
    let comp_out_id = comp_id
        .as_deref()
        .map(|s| json!(s))
        .unwrap_or_else(|| proj_id.clone());
    let mem_enabled = root
        .get("memoryEnabled")
        .map(|n| node_json(Some(n)) != false)
        .unwrap_or(true);
    let mem_json = if mem_enabled {
        crate::memory::index(&node_json(root.get("memory")))
    } else {
        json!({"enabled": false})
    };
    let next = offset.saturating_add(page.len());
    let mut state = json!({
        "projectId": proj_id,
        "projectName": proj_name,
        "composition": {
            "id": comp_out_id,
            "name": node_json(comp_name_val),
            "width": node_json(comp_node.get("w")),
            "height": node_json(comp_node.get("h")),
            "fps": node_json(comp_node.get("fps")),
            "duration": node_json(comp_node.get("dur")),
            "workArea": node_json(comp_node.get("work")),
            "background": node_json(comp_node.get("backgroundFill").or_else(|| comp_node.get("bg"))),
            "playhead": round(time),
            "revision": revision
        },
        "layerCount": total_layers,
        "mediaAssets": null,
        "videoEditingTool": "edit_video",
        "threeDEditingTool": "edit_3d",
        "modelAssets": null,
        "selection": selection,
        "memory": mem_json,
        "layers": null,
        "parameters": if index_only { json!({}) } else { comp_node.get("params").map_or_else(|| json!({}), |n| node_json(Some(n))) },
        "markers": if index_only { json!([]) } else { comp_node.get("markers").map_or_else(|| json!([]), |n| node_json(Some(n))) },
        "availableOperations": crate::commands::OPERATIONS,
        "availableCapabilities": null,
        "pagination": {
            "layerOffset": offset,
            "layerLimit": limit,
            "matchingLayerCount": matching_count,
            "nextLayerOffset": (next < matching_count).then_some(next),
            "indexOnly": index_only,
            "keyframeOffset": key_offset,
            "propertyOffset": prop_offset,
            "propertyLimit": prop_limit,
            "note": "This page is not the whole composition. Discover all targets with indexOnly=true and follow nextLayerOffset until null, or search with layerSearch. Then read layerId and nextPropertyOffset/keyframeOffset for complete target properties. Omitted layers and channels still exist. inputs/powermove-project.json is only the run-start snapshot."
        }
    });
    state["mediaAssets"] = Value::Array(media);
    state["modelAssets"] = Value::Array(models);
    state["layers"] = Value::Array(page);
    // The master bus chain, when there is one.
    if let Some(chain_node) = comp_node.get("audioFx") {
        let chain = node_json(Some(chain_node));
        if chain.as_array().is_some_and(|c| !c.is_empty()) {
            state["composition"]["audioEffects"] = chain;
        }
    }
    Ok(state)
}
fn caption_digest(l: &Value, a: &Value) -> Value {
    let cues = l["d"]["cues"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let offset = count(a, "cueOffset", 0);
    let limit = count(a, "cueLimit", 200);
    let from = l["from"].as_f64().unwrap_or(0.);
    let page = cues
        .iter()
        .skip(offset)
        .take(limit)
        .map(|c| {
            let mut cue = json!({
                "id":c["id"], "start":round(c["start"].as_f64().unwrap_or(0.) + from),
                "end":round(c["end"].as_f64().unwrap_or(0.) + from), "text":c["text"]
            });
            if let Some(words) = c["words"].as_array().filter(|a| !a.is_empty()) {
                cue["words"] = json!(words.len());
            }
            cue
        })
        .collect::<Vec<_>>();
    json!({
        "style":l["d"].get("style").cloned().unwrap_or_else(||json!({})),
        "language":l["d"]["language"], "cueCount":cues.len(), "cueOffset":offset,
        "cueTimes":"composition seconds", "cues":page
    })
}
pub fn timeline(host: &Automation, id: &str, a: &Value) -> Result<Value> {
    let view = host.view(id)?;
    let selection = host.selection(id)?;
    let time = host.playhead(id);
    timeline_from_snapshot(
        &view.snapshot,
        view.revision,
        selection["layers"].clone(),
        time,
        a,
    )
}
pub(crate) fn timeline_from_snapshot(
    snapshot: &pm_kernel::Snapshot,
    revision: u64,
    selection_layers: Value,
    time: f64,
    a: &Value,
) -> Result<Value> {
    timeline_digest(
        snapshot,
        revision,
        selection_layers,
        time,
        a,
        TimelineFormat::Session,
    )
}

/// The headless CLI also reports whether each clip contributes sound.
pub fn timeline_data(published: &pm_kernel::Published, time: f64, a: &Value) -> Result<Value> {
    timeline_digest(
        &published.snapshot,
        published.revision(),
        json!(published.selection.layers()),
        time,
        a,
        TimelineFormat::Cli,
    )
}

#[derive(Clone, Copy)]
enum TimelineFormat {
    Session,
    Cli,
}

fn timeline_digest(
    snapshot: &pm_kernel::Snapshot,
    revision: u64,
    selection_layers: Value,
    time: f64,
    a: &Value,
    format: TimelineFormat,
) -> Result<Value> {
    let root = snapshot
        .root()
        .ok_or_else(|| Error::invalid("Missing document"))?;
    let comp_id = pm_kernel::model::open_comp_id(root);
    let comp_node = pm_kernel::model::comp_node(root, comp_id.as_deref())
        .ok_or_else(|| Error::invalid("Missing layers"))?;
    let offset = count(a, "offset", 0);
    let limit = count(a, "limit", 100);
    let fps = node_num(comp_node.get("fps")).unwrap_or(30.);
    let duration = node_json(comp_node.get("dur"));
    let work_area = node_json(comp_node.get("work"));
    let project_id = node_json(root.get("id"));
    let total = pm_kernel::model::layers_of(comp_node).count();
    let mut queries: Option<pm_kernel::queries::QueryContext> = None;
    let mut strips = Vec::with_capacity(limit.min(total.saturating_sub(offset)));
    for (index, layer) in pm_kernel::model::layers_of(comp_node)
        .enumerate()
        .skip(offset)
        .take(limit)
    {
        let field = |key: &str| node_json(layer.get(key));
        let flag = |key: &str| layer.get(key).and_then(Node::as_bool) == Some(true);
        let from = node_num(layer.get("from")).unwrap_or(0.);
        let dur = node_num(layer.get("dur")).unwrap_or(0.);
        let mut evaluate = |path: &str, t: f64| -> Result<Value> {
            let id = node_str(layer.get("id")).ok_or_else(|| Error::invalid("Missing layer id"))?;
            let q = queries
                .get_or_insert_with(|| pm_kernel::queries::QueryContext::new(&snapshot.document));
            Ok(json_value(
                &q.evaluate(None, id, path, t).map_err(Error::kernel)?,
            ))
        };
        let visible = if matches!(layer.get("on").map(Node::kind), Some(NodeKind::Object(_))) {
            evaluate("l.on", time)?
        } else {
            field("on")
        };
        let protected = match layer.get("locked_intent").map(Node::kind) {
            Some(NodeKind::Object(locks)) => locks
                .iter()
                .filter(|(_, v)| !matches!(v.kind(), NodeKind::Null | NodeKind::Bool(false)))
                .map(|(key, _)| key.to_string_lossy())
                .collect::<Vec<_>>(),
            _ => Vec::new(),
        };
        let mut strip = json!({
            "id": field("id"), "index": index, "name": field("name"), "type": field("type"),
            "from": from, "end": from + dur, "duration": dur,
            "startFrame": (from*fps).round(), "endFrame": ((from+dur)*fps).round(),
            "group": field("group").as_str(), "parent": field("parent").as_str(),
            "locked": flag("lock"), "protected": protected, "visible": visible,
            "solo": flag("solo"), "shy": flag("shy"), "color": field("color")
        });
        if let Some(label) = layer.get("labelColor") {
            strip["labelColor"] = node_json(Some(label));
        }
        if matches!(node_str(layer.get("type")), Some("video" | "audio")) {
            let data = |key: &str| layer.get("d").and_then(|d| d.get(key));
            let animated = |key: &str| {
                data(key).is_some_and(|n| {
                    n.get("kf")
                        .and_then(Node::as_array)
                        .is_some_and(|k| !k.is_empty())
                        || node_str(n.get("expr")).is_some_and(|e| !e.is_empty())
                })
            };
            let mut timing = |key: &str, default: f64| -> Result<f64> {
                if animated(key) {
                    return Ok(evaluate(&format!("c.{key}"), from)?
                        .as_f64()
                        .unwrap_or(default));
                }
                // Split clips can store a still source offset inside a channel.
                Ok(data(key)
                    .and_then(|n| n.as_f64().or_else(|| node_num(n.get("v"))))
                    .unwrap_or(default))
            };
            let trim = timing("trim", 0.)?;
            let speed = timing("speed", 1.)?;
            let is_animated = ["trim", "speed", "sourceTime", "timeRemap"]
                .into_iter()
                .any(animated)
                || data("timeRemap").and_then(Node::as_bool) == Some(true);
            if let Some(asset) = data("asset") {
                strip["assetId"] = node_json(Some(asset));
            }
            strip["sourceIn"] = json!(trim);
            strip["speed"] = json!(speed);
            strip["animatedTiming"] = json!(is_animated);
            strip["sourceOut"] = json!((!is_animated).then_some(trim + dur * speed));
            let embedded = data("embeddedAudio").and_then(Node::as_bool) == Some(true);
            strip["embeddedAudio"] = json!(embedded);
            if matches!(format, TimelineFormat::Cli) {
                let audio = strip["type"] == "audio";
                let gain = data(if audio { "gain" } else { "audioGain" });
                let silent = gain
                    .and_then(|g| {
                        g.as_f64().or_else(|| {
                            node_num(g.get("v")).filter(|_| {
                                g.get("kf")
                                    .and_then(Node::as_array)
                                    .is_none_or(<[_]>::is_empty)
                            })
                        })
                    })
                    .is_some_and(|g| g <= 1e-3);
                let muted = ["audioMuted", "muted"]
                    .into_iter()
                    .any(|key| data(key).and_then(Node::as_bool) == Some(true));
                strip["audible"] = json!((audio || embedded) && !muted && !silent);
            }
        }
        strips.push(strip);
    }
    let reported_fps = match format {
        TimelineFormat::Session => json!(fps),
        TimelineFormat::Cli => node_json(comp_node.get("fps")),
    };
    let next = offset.saturating_add(limit);
    let mut out = json!({
        "projectId": project_id, "revision": revision, "fps": reported_fps, "duration": duration,
        "playhead": time, "workArea": work_area, "selection": selection_layers, "total": total,
        "offset": offset, "nextOffset": (next < total).then_some(next),
        "stackOrder":"Topmost first. Each layer has its own strip; overlaps are composited in stack order."
    });
    out["strips"] = Value::Array(strips);
    if a["cuts"] == true {
        let layers = pm_kernel::model::layers_of(comp_node);
        let mut p = json!({"fps":fps});
        if pm_kernel::model::layers_of(comp_node)
            .any(|l| l.get("cuts").is_some() || l.get("held").is_some())
        {
            // Cut review needs the open clips, never the other compositions or media.
            p["layers"] = Value::Array(layers.map(|l| node_json(Some(l))).collect());
        }
        let cuts = crate::cut_review::list(&p);
        let held = crate::cut_review::list_held(&p, &cuts);
        out["cuts"] = Value::Array(cuts);
        out["held"] = Value::Array(held);
    }
    Ok(out)
}
