//! The one list of what the edit API can do. The parser takes the operations and their keys from here and the router its
//! paths, so what is not listed does not run; `GET /v1/operations` serves it, and the MCP bridge
//! (`Tools/sqmcp/Sources/sqmcp/Reference.swift`) is written from it. A test is red while that file is behind:
//! `SQ_WRITE_BRIDGE=1 cargo test -p sq-edit-api --lib the_bridge_file` writes it again.

use serde_json::{Value, json};

/// One operation of `POST /v1/commit`.
pub struct Operation {
    pub name: &'static str,
    /// `key`, `key?` (may be left out), either with `: what it takes`; separated by commas.
    pub fields: &'static str,
    /// What it does, for an agent that sees only this list.
    pub about: &'static str,
}

/// One path of the API.
pub struct Endpoint {
    pub method: &'static str,
    /// `{id}` stands for one path part.
    pub path: &'static str,
    /// Keys of the body (or the query of a GET), as `Operation::fields`.
    pub fields: &'static str,
    pub about: &'static str,
}

const fn op(name: &'static str, fields: &'static str, about: &'static str) -> Operation {
    Operation { name, fields, about }
}

const fn get(path: &'static str, fields: &'static str, about: &'static str) -> Endpoint {
    Endpoint { method: "GET", path, fields, about }
}

const fn post(path: &'static str, fields: &'static str, about: &'static str) -> Endpoint {
    Endpoint { method: "POST", path, fields, about }
}

/// How the values are written, for `OPERATIONS` and `ENDPOINTS`.
pub const VALUES: &str = "A time is {\"value\": n, \"timescale\": n} or a number of seconds; a range is {\"start\": time, \"duration\": time}. \
Ids come from GET /v1/state and GET /v1/clip/{id}/params. Keys and layer times count from the start of the clip, all other times from the start of the sequence.";

/// Every operation, in the order errors and `ALL_NAMES` give them.
pub const OPERATIONS: &[Operation] = &[
    op("razor", "at, tracks?: ids", "Cuts at a time, on every unlocked track or on these."),
    op("rippleDelete", "clips: ids", "Removes clips and closes the gap."),
    op("lift", "clips: ids", "Removes clips and leaves the gap."),
    op("extract", "range, tracks?: ids", "Cuts a range out and closes the gap."),
    op("liftRange", "range, tracks?: ids", "Empties a range."),
    op("trim", "clip, edge: head|tail, by: time, linked?: false = this clip only", "Moves one edge of a clip."),
    op("rippleTrim", "clip, edge: head|tail, by: time, linked?", "Moves one edge; what follows moves along."),
    op("move", "clip, to: time, track?: id", "Puts a clip at a time, also on another track."),
    op("slip", "clip, by: time", "Shows another part of the source in the same place."),
    op("slide", "clip, by: time", "Moves a clip between its neighbors, which give way."),
    op("roll", "clip, by: time", "Moves the cut at the end of a clip."),
    op("toggleEnabled", "clips: ids", "Switches clips off or on."),
    op("addMarker", "at, name?", "Adds a sequence marker."),
    op("link", "clips: ids", "Links picture and sound."),
    op("unlink", "clips: ids", "Unlinks clips from their partners."),
    op("setPixelAspect", "media, aspect?: {num, den}", "Pixel aspect of a media item; none = from the file."),
    op("removeClip", "clips: ids, ripple?: bool", "Removes clips, with or without closing the gap."),
    op("addTrack", "kind: video|audio", "Adds a track."),
    op("setClipSpeed", "clip, speed: {num, den}", "Constant forward speed."),
    op("setTrackState", "track, mute?, solo?, lock?, visible?", "Switches of a track."),
    op(
        "setSequenceSettings",
        "sequence?, width?, height?, fps?, sampleRate?",
        "Changes a sequence; its content is not conformed.",
    ),
    op(
        "addClip",
        "media, at, track?, sourceIn?: time, sourceOut?: time, duration?: time, linkAudio?: bool, mode?: overwrite|insert, streams?: both|video|audio",
        "Places a media item on the timeline.",
    ),
    op("createSequence", "name, width, height, fps, sampleRate?", "Makes a sequence and opens it."),
    op("setActiveSequence", "sequence", "Opens a sequence."),
    op("deleteSequence", "sequence", "Deletes a sequence, not the last one and none that another one plays."),
    op("renameSequence", "sequence, name", "Renames a sequence."),
    op("createFolder", "name, parent?: folder id", "Makes a folder in the Project panel."),
    op(
        "duplicateSequence",
        "sequence, name?, width?, height?, conform?: fill|fit",
        "Copies a sequence with everything in it, also in another size (texts stay inside the picture), and opens the copy. Several sizes = several of these in one commit.",
    ),
    op("moveSequence", "sequence, folder?, index?", "Moves a sequence into a folder or to another place in it."),
    op("combine", "clips: ids, name?", "Puts clips into a sequence of their own that one clip plays."),
    op("uncombine", "clips: ids", "Puts the content of a combined clip back."),
    op("syncAudio", "clip, to: clip, retime?: bool", "Lines a clip up with another one by timecode or sound."),
    op("setParam", "clip, param: path, value", "Sets a parameter (paths: GET /v1/clip/{id}/params) that has no keys."),
    op("addEffect", "clip, effect: kind, index?", "Adds an effect (GET /v1/effects)."),
    op("removeEffect", "clip, effect: id", "Removes an effect."),
    op(
        "addTransition",
        "clip?, edge?: head|tail, between?: [clip, clip], kind, duration, alignment?: center|start|end",
        "Adds a transition (GET /v1/transitions) at a clip's edge or between two touching clips.",
    ),
    op("removeTransition", "transition: id", "Removes a transition."),
    op(
        "applyPreset",
        "clip, preset: id or name, at?: head|tail, mode?: absolute|relative",
        "Applies an effect preset (GET /v1/effectPresets).",
    ),
    op(
        "setKeyframe",
        "clip, param: path, at, value, interpolation?: linear|hold|bezier, ease?: linear|easeIn|easeOut|easeInOut, inHandle?: {influence, speed?}, outHandle?: {influence, speed?}",
        "Sets a key; one at the same time is replaced.",
    ),
    op("removeKeyframe", "clip, param: path, at", "Removes a key."),
    op("moveKeyframe", "clip, param: path, from: time, to: time", "Moves a key."),
    op("shiftKeyframes", "clip, param?: path, by: time, after?: time", "Moves many keys at once."),
    op(
        "addGraphic",
        "track, at, duration, name?, layers: [text layer fields, bottom first]",
        "Makes ONE graphic with several texts in it.",
    ),
    op(
        "setTextLayer",
        "clip, layer, name?, text?, font?, size?, color?, weight?, align?, position?: {x, y} from the center, scale?, rotation?, opacity?, italic?, tracking?, lineSpacing?, allCaps?, style?",
        "Changes a text inside a graphic.",
    ),
    op(
        "addTextLayer",
        "clip, text, index?, name?, font?, size?, color?, weight?, align?, position?, scale?, rotation?, opacity?, italic?, tracking?, lineSpacing?, allCaps?, style?",
        "Adds a text to a graphic.",
    ),
    op("removeTextLayer", "clip, layer", "Removes one text (or shape) from a graphic."),
    op("moveTextLayer", "clip, layer, to: time", "Shows a text from another time on, as long as before."),
    op("trimTextLayer", "clip, layer, edge: head|tail, to: time", "Sets when a text appears or goes."),
    op("orderTextLayer", "clip, layer, index: 0 = bottom", "Puts a text above or below the others."),
    op(
        "duplicateClip",
        "clips: ids, at?",
        "Copies clips with look and keys, right after them or at a time (overwrites).",
    ),
    op(
        "replaceClip",
        "clip, media, sourceIn?: time",
        "The clip plays other media; place, length, effects and keys stay.",
    ),
    op("setInOut", "in?: time, out?: time, clear?: bool", "Sets or clears the In and Out points."),
    op("setCaption", "caption, text?, from?: time, to?: time", "Changes text or times of a caption."),
    op("splitCaption", "caption, at", "Splits a caption in two."),
    op("mergeCaptions", "captions: ids", "Joins captions of one track."),
    op("removeCaptions", "captions: ids", "Removes captions."),
    op("setCaptionStyle", "style: default|outline|pill or one in use, track?", "Sets the look of the captions."),
    op(
        "addTextAnimator",
        "clip, layer, effect: fade|pop|slide|typewriter|blur|wave|pulse, side?: in|out, unit?: character|word|line, order?, easing?, duration?: ms, stagger?: ms, direction?, distance?, blur?, loops?, overshoot?, cursor?",
        "Lets a text come in or go out letter by letter, word by word or line by line (GET /v1/textAnimators).",
    ),
    op(
        "setTextAnimator",
        "clip, layer, side?: in|out, effect?, unit?, order?, easing?, duration?, stagger?, direction?, distance?, blur?, loops?, overshoot?, cursor?",
        "Changes a text animator.",
    ),
    op(
        "setTextAccent",
        "clip, layer, from?: word index, to?: word index, color?, clear?: bool",
        "Colors words of a text.",
    ),
    op(
        "addMask",
        "clip, shape: ellipse|rectangle, center?: {x, y} 0...1, size?: {x, y} 0...1, feather?: px, invert?, name?",
        "Adds a mask.",
    ),
    op("removeTextAnimator", "clip, layer, side?: in|out", "Removes a text animator."),
    op(
        "addZoomCut",
        "outgoing: clip, incoming: clip, direction: in|out, outFrames?, inFrames?, fadeFrames?, asLayer?: bool, track?",
        "A zoom through the cut between two touching clips.",
    ),
    op("addAdjustmentLayer", "track, at, duration, name?", "Places an adjustment layer."),
    op(
        "insertTemplate",
        "template: id or name, track, at, duration?, fields?: {name: value}",
        "Places a title template (GET /v1/templates).",
    ),
];

/// Every path.
pub const ENDPOINTS: &[Endpoint] = &[
    get(
        "/v1/state",
        "",
        "The project: sequences, tracks, clips, captions, media, folders, playhead and what is selected.",
    ),
    get("/v1/operations", "", "This list."),
    get("/v1/clip/{id}/params", "", "Every parameter, effect, mask and text of one clip."),
    get("/v1/gaps", "sequence?", "Gaps between clips and black stretches."),
    post("/v1/commit", "sequence, operations, name?, dryRun?", "Runs operations as ONE undo step, all or nothing."),
    post("/v1/undo", "expectedName?", "Takes the last agent step back."),
    post("/v1/redo", "expectedName?", "Does the last agent step again."),
    post(
        "/v1/selection",
        "clips?: ids, captions?: ids, textLayers?: {clip, layers}",
        "Selects exactly this; no undo step.",
    ),
    post("/v1/playhead", "at", "Moves the playhead."),
    post("/v1/import", "paths", "Imports media files."),
    post("/v1/importPremiere", "path, dryRun?", "Imports a Premiere project."),
    post(
        "/v1/export",
        "path, sequence?, preset?, range?: entire|inOut|{start, end}",
        "Starts an export; answers a job.",
    ),
    get("/v1/presets", "", "Export presets."),
    get("/v1/jobs/{id}", "", "How a long job stands."),
    post("/v1/save", "path?, overwrite?", "Saves the project."),
    post("/v1/open", "path, discard?", "Opens a project."),
    get("/v1/effects", "", "Effects and their parameters."),
    get("/v1/effectPresets", "", "Effect presets."),
    get("/v1/transitions", "", "Transitions."),
    get("/v1/textAnimators", "", "Text animators and their ranges."),
    get("/v1/templates", "", "Title templates."),
    post("/v1/templates", "clips, name, folder?", "Saves clips as a title template."),
    get("/v1/fonts", "", "Font families."),
    get("/v1/captionStyles", "", "Caption styles and looks."),
    post(
        "/v1/addCaptions",
        "clip?, sequence?, style?, look?, words?, wordByWord?, wordsPerCaption?, position?, positionY?, size?, color?, shadow?, box?, font?, weight?",
        "Makes captions from the speech or from given words.",
    ),
    post(
        "/v1/capture",
        "at: time or times, sequence?, width?, contactSheet?: {from, to, count}",
        "Pictures of the timeline as PNG files.",
    ),
    post("/v1/media/frames", "media, at?, count?, width?", "Frames of a media item as PNG files."),
    post("/v1/media/transcript", "media?, clip?", "What is said, with times."),
    post("/v1/media/levels", "media?, clip?, sequence?, from?, to?", "Loudness and silences."),
    post("/v1/media/scenes", "media", "Not available yet."),
];

/// The names of `OPERATIONS`.
pub const NAMES: [&str; OPERATIONS.len()] = {
    let mut out = [""; OPERATIONS.len()];
    let mut i = 0;
    while i < out.len() {
        out[i] = OPERATIONS[i].name;
        i += 1;
    }
    out
};

/// `(key, may be left out, what it takes)` of a field list.
pub fn keys(fields: &'static str) -> Vec<(&'static str, bool, &'static str)> {
    let mut parts: Vec<&'static str> = Vec::new();
    let (mut depth, mut start) = (0_i32, 0);
    for (i, c) in fields.char_indices() {
        match c {
            '{' | '[' => depth += 1,
            '}' | ']' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(&fields[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&fields[start..]);
    parts
        .into_iter()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (key, takes) = p.split_once(':').unwrap_or((p, ""));
            (key.trim().trim_end_matches('?'), key.trim().ends_with('?'), takes.trim())
        })
        .collect()
}

/// Whether the API has `path`.
pub(crate) fn has_path(path: &str) -> bool {
    ENDPOINTS.iter().any(|e| match e.path.split_once("{id}") {
        Some((before, after)) => path
            .strip_prefix(before)
            .and_then(|rest| rest.strip_suffix(after))
            .is_some_and(|id| !id.is_empty() && !id.contains('/')),
        None => e.path == path,
    })
}

/// `GET /v1/operations`.
pub(crate) fn json() -> Value {
    let list = |fields| -> Vec<Value> {
        keys(fields)
            .into_iter()
            .map(|(key, optional, takes)| {
                let mut v = json!({"key": key, "optional": optional});
                if !takes.is_empty() {
                    v["takes"] = json!(takes);
                }
                v
            })
            .collect()
    };
    let operations: Vec<Value> =
        OPERATIONS.iter().map(|o| json!({"op": o.name, "fields": list(o.fields), "about": o.about})).collect();
    let endpoints: Vec<Value> = ENDPOINTS
        .iter()
        .map(|e| json!({"method": e.method, "path": e.path, "fields": list(e.fields), "about": e.about}))
        .collect();
    json!({"values": VALUES, "operations": operations, "endpoints": endpoints})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit_operation::EditOperation;
    use std::fmt::Write as _;

    /// The Swift file of the bridge: names for the schema, the lists as the text an agent reads.
    fn bridge() -> String {
        let mut s = String::from(
            "// Written by sq-edit-api from crates/sq-edit-api/src/reference.rs. Not edited by hand:\n\
             // SQ_WRITE_BRIDGE=1 cargo test -p sq-edit-api --lib the_bridge_file\n\nlet operationNames: [String] = [\n",
        );
        for o in OPERATIONS {
            let _ = writeln!(s, "    \"{}\",", o.name);
        }
        let _ = write!(s, "]\n\nlet operationsReference = #\"\"\"\n{VALUES}\n");
        for o in OPERATIONS {
            let _ = writeln!(s, "{}{{{}}} {}", o.name, o.fields, o.about);
        }
        s.push_str("\"\"\"#\n\nlet endpointsReference = #\"\"\"\n");
        for e in ENDPOINTS {
            let _ = writeln!(s, "{} {} {{{}}} {}", e.method, e.path, e.fields, e.about);
        }
        s.push_str("\"\"\"#\n");
        s
    }

    #[test]
    fn the_bridge_file_names_what_the_api_has() {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Tools/sqmcp/Sources/sqmcp/Reference.swift");
        if std::env::var_os("SQ_WRITE_BRIDGE").is_some() {
            std::fs::write(&path, bridge()).expect("written");
        }
        let there = std::fs::read_to_string(&path).unwrap_or_default().replace("\r\n", "\n");
        assert!(
            there == bridge(),
            "Reference.swift is behind: SQ_WRITE_BRIDGE=1 cargo test -p sq-edit-api --lib the_bridge_file"
        );
    }

    #[test]
    fn every_listed_operation_is_parsed_and_names_its_required_keys() {
        for o in OPERATIONS {
            let said = |v: &Value| match serde_json::from_value::<EditOperation>(v.clone()) {
                Ok(_) => String::new(),
                Err(e) => e.to_string(),
            };
            let bare = said(&json!({"op": o.name}));
            assert!(!bare.contains("unknown op") && !bare.contains("not built"), "{}: {bare}", o.name);
            assert!(!o.about.is_empty() && !o.fields.contains("\"\"\""));
            assert!(said(&json!({"op": o.name, "nonsense": 1})).contains("nonsense"), "{}", o.name);
            let own = keys(o.fields);
            assert!(own.iter().all(|(k, ..)| !k.is_empty() && k.chars().all(char::is_alphanumeric)), "{own:?}");
        }
        for path in crate::perceive::PerceiveRequest::POST_PATHS {
            assert!(has_path(path), "{path}");
        }
        assert!(has_path("/v1/jobs/export-1") && !has_path("/v1/jobs/") && !has_path("/v1/clip/x/y/params"));
        let mut names = NAMES.to_vec();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), OPERATIONS.len(), "one row each");
    }
}
