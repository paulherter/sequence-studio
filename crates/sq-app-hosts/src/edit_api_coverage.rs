//! What the edit API answers for every command of the app. A command without an answer does not compile: the tables below
//! are matches without a catch-all arm. A command the API cannot do yet is `Missing` with its reason and stands in
//! `OPEN_GAPS`, a list that only gets shorter.

use sq_draw_monitor::monitor_panel_model::ProgramMenuAction;
use sq_edit_api::edit_operation::EditOperation;
use sq_edit_api::reference::ENDPOINTS;
use sq_editor_session::ProjectMenuAction;
use sq_timeline_ui::TimelineMenuAction;
use sq_uikit::editor_command::EditorCommand;

/// How an agent does what a command does.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Answer {
    /// Operations of `POST /v1/commit`.
    Op(&'static [&'static str]),
    /// An endpoint of its own.
    Call(&'static str),
    /// Not an edit: playback, the look of a panel, the owner's own tools and settings.
    ViewOnly(&'static str),
    /// The same as this editor command (menus).
    Command(EditorCommandName),
    /// No way through the API yet, and why.
    Missing(&'static str),
}

type EditorCommandName = &'static str;

use Answer::{Call, Command, Missing, Op, ViewOnly};

/// One table: the match (exhaustive, no `_`) and the same rows as data.
macro_rules! answers {
    ($table:ident, $exhaustive:ident, $enum:ident { $($($name:ident)|+ => $answer:expr,)+ }) => {
        const $table: &[(&str, Answer)] = &[$($((stringify!($name), $answer),)+)+];
        /// Compiles only while every case has a row.
        #[allow(dead_code)]
        fn $exhaustive(c: &$enum) -> Answer {
            match c { $($($enum::$name { .. })|+ => $answer,)+ }
        }
    };
}

const PLAYBACK: Answer = ViewOnly("plays or stops the picture for the person at the screen");
const PANEL: Answer = ViewOnly("only changes how a panel looks");
const MODE: Answer = ViewOnly("a mode of the owner's own mouse and keys; an operation says what it does itself");
const OWN: Answer = ViewOnly("the owner's own settings");
const SEEK: Answer = Call("/v1/playhead");
const IN_OUT: Answer = Op(&["setInOut"]);
const SELECT: Answer = Call("/v1/selection");
const MARKER: Answer = Missing("a marker can be added, not changed or removed");
const GROUPS: Answer = Missing("groups and bundles have no operation");
const RETIME: Answer = Missing("only one constant forward speed can be set");
const ANGLES: Answer = Missing("angles clips have no operation");
const STORY: Answer = Missing("attached clips and storylines have no operation");
const PROPOSED: Answer = Missing("proposed cuts are not in the state");
const ANALYSIS: Answer = Missing("needs an analysis the API cannot start yet");
const FILES: Answer = Missing("opens a file dialog the API has no path parameter for");
const PROJECT: Answer = Missing("the project file can be saved and opened, nothing else");

answers!(EDITOR, editor_answer, EditorCommand {
    ShuttleReverse | ShuttleStop | ShuttleForward | ShuttleSlowReverse | ShuttleSlowForward | PlayPause | PlayToOut
        | PlayInToOut | ToggleLoop | PlayInToOutRoll | PlayAround | PlayFromStart | ToggleAudioScrubbing => PLAYBACK,
    StepBackward | StepForward | StepBackward5 | StepForward5 | StepBackward10 | StepForward10 | NextKeyframe
        | PreviousKeyframe | PreviousEditPoint | NextEditPoint | GoToStart | GoToEnd | NextEditPointAnyTrack
        | PreviousEditPointAnyTrack | NextMarker | PreviousMarker | GoToSelectedClipStart | GoToSelectedClipEnd
        | NextSplitPoint | PreviousSplitPoint | GoToTimecode | GoToIn | GoToOut => SEEK,
    MarkIn | MarkOut | ClearInOut | MarkClip | ClearIn | ClearOut | MarkSelection
        | MarkOverhang => IN_OUT,
    SelectClipAtPlayhead | DeselectAll | SelectLayerAbove | SelectLayerBelow | SelectAll | SelectNextClip
        | SelectPreviousClip => SELECT,
    SelectLeftEdge | SelectRightEdge => ViewOnly("trim and roll name the clip and the edge themselves"),
    Solo | MuteTracks | ToggleLockOfTargets => Op(&["setTrackState"]),
    ToggleTrackTarget | ToggleAllTargets | ToggleVideoTargets | ToggleAudioTargets => MODE,
    Tool | SlipKeyframesStayTool | ToggleTrimType | ToggleTrimMode | ToggleSnapping | ToggleLinkedSelection
        | ToggleMagnetic | ToggleSelectionFollowsPlayhead => MODE,
    Unlink | DetachAudio => Op(&["unlink"]),
    Link => Op(&["link"]),
    TrimToRange => Op(&["trim", "liftRange"]),
    ExportFrame => Call("/v1/capture"),
    NewBin => Op(&["createFolder"]),
    Lift | DeleteSelectionOnly => Op(&["lift", "liftRange"]),
    Extract | CutOut | CloseGapAtPlayhead | RemoveSilences | RemoveFillerWords => Op(&["extract"]),
    Insert | Overwrite | PlaceOnTop | AppendToMainTrack => Op(&["addClip"]),
    FitToFill => Op(&["addClip", "setClipSpeed"]),
    AddMarker => Op(&["addMarker"]),
    AddAndEditMarker => Op(&["addMarker"]),
    EditMarker | ClearMarker | ClearAllMarkers => MARKER,
    Bleep | NewTone | ToneSettings => Missing("tones cannot be made"),
    AddEdit | AddEditAllTracks => Op(&["razor"]),
    JumpCutAlternate => Op(&["razor", "move"]),
    RippleTrimPrevious | RippleTrimNext => Op(&["rippleTrim"]),
    ExtendEdit | RollTrimPrevious | RollTrimNext | NudgeAudioEditLeft | NudgeAudioEditRight | NudgeVideoEditLeft
        | NudgeVideoEditRight => Op(&["roll"]),
    TrimPrevious | TrimNext | TrimBackward | TrimForward | TrimBackward5 | TrimForward5 | SplitEditAudio
        | SplitEditVideo | JCut | LCut | JCutByOffset | LCutByOffset => Op(&["trim"]),
    EnableClip => Op(&["toggleEnabled"]),
    Duplicate | Copy | Paste | PasteToTargets => Op(&["duplicateClip"]),
    PasteInsert => Missing("a copy at a time of its own overwrites; it cannot push the rest along"),
    Cut => Op(&["lift"]),
    PasteAttributes => Op(&["setParam", "addEffect", "setKeyframe"]),
    MoveSelectionUp | MoveSelectionDown | NudgeLeft | NudgeRight | NudgeLeft5 | NudgeRight5 | NudgeLeft10
        | NudgeRight10 | LiftOffMainTrack | PutOnMainTrack => Op(&["move"]),
    MoveClipLeft | MoveClipRight => Missing("clips of the main track cannot be swapped in one operation"),
    SlideLeft | SlideRight | SlideLeft5 | SlideRight5 => Op(&["slide"]),
    SlipLeft | SlipRight | SlipLeft5 | SlipRight5 => Op(&["slip"]),
    Group | Ungroup | Bundle | Unbundle => GROUPS,
    Combine => Op(&["combine"]),
    Unnest => Op(&["uncombine"]),
    MakeSubclip => Missing("subclips have no operation"),
    EditOriginal => ViewOnly("opens the file in another program"),
    JoinCuts => Missing("a cut cannot be joined again, only undone"),
    ExtendToSequenceEnd => Missing("the flag of an adjustment layer has no operation"),
    SaveAsTemplate => Call("/v1/templates"),
    ToggleAnimationZones => Missing("the animation zones of a title have no operation"),
    Delete => Op(&["lift", "removeTextLayer", "removeTransition", "removeCaptions"]),
    RippleDelete => Op(&["rippleDelete"]),
    DeleteProjectItems => Missing("deleteSequence covers sequences; media and folders have no operation"),
    MatchFrame | ReverseMatchFrame => ViewOnly("shows a frame in the Source monitor"),
    SpeedDuration => Op(&["setClipSpeed"]),
    ReverseClip | ToggleTimeRemapping | RemoveTimeRemapping | AddSpeedPoint | SpeedRampPreset => RETIME,
    AddFrameHold | InsertFrameHold => RETIME,
    Undo => Call("/v1/undo"),
    Redo => Call("/v1/redo"),
    NextWeakTracking => ViewOnly("walks through the weak spots of a track for the person looking"),
    ProjectListView | ProjectIconView | ProjectThumbnailSmaller | ProjectThumbnailLarger | UiScaleLarger | UiScaleSmaller
        | UiScaleReset | ZoomIn | ZoomOut | ZoomFit | VideoTracksTaller | VideoTracksShorter | AudioTracksTaller
        | AudioTracksShorter | MinimizeAllTracks | ExpandAllTracks | AllTracksTaller | AllTracksShorter | ToggleFitTracks
        | TrackHeightSmall | TrackHeightMedium | TrackHeightLarge | TrackHeightAuto | FocusPanel | MaximizePanel
        | MaximizeActivePanel | ResetLayout | SelectNextPanel | SelectPreviousPanel | ToggleHoverScrub | Find
        | ToggleCaptionsInMonitor | ToggleSafeAreas | ToggleOverlays | ViewGamma | DisplayView | ThumbnailMode => PANEL,
    ImportMedia => Call("/v1/import"),
    NewSequence => Op(&["createSequence"]),
    Save | SaveAs => Call("/v1/save"),
    OpenProject => Call("/v1/open"),
    Export | QuickExport => Call("/v1/export"),
    NewProject | SaveCopy | Revert | CloseProject | ProjectNotes => PROJECT,
    SequenceSettings => Op(&["setSequenceSettings"]),
    SetToFrameSize | SetToFillFrame | TogglePunchIn | PunchInCuts => Op(&["setParam"]),
    SplitScreen => Op(&["setParam", "addMask"]),
    KeyboardShortcuts | Preferences => OWN,
    QuickApply => Op(&["addEffect", "addTransition", "applyPreset"]),
    EaseLinear | EasyEase | EaseIn | EaseOut | ToggleHoldInterpolation | AddKeyframe | DynamicZoomIn | DynamicZoomOut
        | EditDynamicZoom => Op(&["setKeyframe"]),
    AudioGain | AudioGainDown | AudioGainUp | AudioGainDown6 | AudioGainUp6 | MatchLoudness => Op(&["setParam"]),
    AutoDuck | ProjectLiveDucking => Missing("ducking has no operation"),
    AddBeatMarkers | AddMarkersOnDownbeats | CutToBeats | SnapToBeats | FitMusicToLength | CheckCuts | AutoReframe
        | Anonymize | Stabilize | FindSceneChanges | MatchColorToClip | AddSubjectMask => ANALYSIS,
    WhooshAtCuts => Missing("the sounds of the Library are not listed"),
    Voiceover => Missing("the voices are not listed and the text has no call"),
    RecordVoiceOver => ViewOnly("records the microphone, which only the person at the desk starts"),
    ReviewProposedCuts | AcceptProposedCuts | RejectProposedCuts | AcceptProposedCutAtPlayhead
        | RejectProposedCutAtPlayhead => PROPOSED,
    SyncAudioToReference => Op(&["syncAudio"]),
    FillReel | ReplaceClipFromSource | ReplaceClipFromProject => Op(&["replaceClip"]),
    ReplaceMode => Op(&["replaceClip", "setClipSpeed"]),
    TagDialogue | TagMusic | TagSFX => Missing("the audio role of a clip has no operation"),
    VoiceChain | DisguiseVoice => Op(&["addEffect", "applyPreset"]),
    VideoFadeIn | VideoFadeOut | ApplyVideoTransition | ApplyAudioTransition | ApplyDefaultTransitions =>
        Op(&["addTransition"]),
    CreateAnglesClip | SwitchAngle => ANGLES,
    FitBlurredFill | FitCard | RemoveBlurredFill => Missing("the blurred fill behind a clip has no operation"),
    InsertSpacer => Missing("time cannot be inserted without a clip"),
    SetAttachPoint | PasteAttached | AttachBacktimed | CreateStoryline | StorylineRippleDelete => STORY,
    SetPosterFrame | ClearPosterFrame => Missing("the poster frame of a media item has no operation"),
    KeywordAtPlayhead | AddTitle => Op(&["addGraphic"]),
    AutoCaptions => Call("/v1/addCaptions"),
    ExportMarkersCSV => Call("/v1/state"),
    AddVideoTrack | AddAudioTrack => Op(&["addTrack"]),
    RemoveEmptyTracks | DeleteTrack => Missing("a track can be added, not removed"),
    ImportTimeline | ExportEDL | ExportFCPXML | ExportFinalCutXML | ExportOpenTimelineIO | ImportLottie
        | ImportMotionGraphicsTemplate | ImportPremierePresets | ImportProject => FILES,
    ImportPremiereProject => Call("/v1/importPremiere"),
});

const MEDIA: Answer = Missing("settings of a media item have no operation");

answers!(PROJECT_MENU, project_answer, ProjectMenuAction {
    NewFolder => Command("NewBin"),
    NewColorMatte => Missing("a color matte has no operation"),
    NewAdjustmentLayer => Op(&["addAdjustmentLayer"]),
    NewSequence => Command("NewSequence"),
    ImportMedia => Command("ImportMedia"),
    Find | GoUp | ToggleHoverScrub | SelectLabelGroup | ToggleColumn | ResetColumns => PANEL,
    OpenInSource => ViewOnly("shows the item in the Source monitor"),
    OpenInTimeline => Op(&["setActiveSequence"]),
    Insert => Command("Insert"),
    Overwrite => Command("Overwrite"),
    SequenceFromClip => Op(&["createSequence", "addClip"]),
    MakeSubclip => Command("MakeSubclip"),
    EditOriginal => Command("EditOriginal"),
    Rename => Missing("renameSequence covers sequences; media and folders have no operation"),
    DeletePoster => Command("ClearPosterFrame"),
    Reveal => ViewOnly("shows the file in the file manager"),
    ReplaceMedia | LocateMedia | SetDeinterlace | SetLabel | SetAudioChannels | ClearUsedMedia | ExtractAudio
        | ConformToConstantFrameRate => MEDIA,
    Delete => Command("DeleteProjectItems"),
    SetPixelAspect | CustomPixelAspect => Op(&["setPixelAspect"]),
    CreateAnglesClip => Command("CreateAnglesClip"),
    FillReel => Command("FillReel"),
});

answers!(TIMELINE_MENU, timeline_answer, TimelineMenuAction {
    Cut => Command("Cut"),
    Copy => Command("Copy"),
    Paste => Command("Paste"),
    PasteInsert => Command("PasteInsert"),
    PasteAttributes => Command("PasteAttributes"),
    Delete => Command("Delete"),
    RippleDelete => Command("RippleDelete"),
    Unlink => Command("Unlink"),
    Link => Command("Link"),
    Nest => Command("Combine"),
    Group => Command("Group"),
    Ungroup => Command("Ungroup"),
    Rename => Missing("a clip cannot be renamed"),
    Bundle => Command("Bundle"),
    Unbundle => Command("Unbundle"),
    EditOriginal => Command("EditOriginal"),
    RevealInProject => ViewOnly("shows the media in the Project panel"),
    Unnest => Command("Unnest"),
    AddClipMarker => Missing("markers go on the sequence, not on a clip"),
    Enable => Command("EnableClip"),
    UseTake => Missing("takes have no operation"),
    SetToFrameSize => Command("SetToFrameSize"),
    SetToFillFrame => Command("SetToFillFrame"),
    EditCaption => Op(&["setCaption"]),
    SplitCaption => Op(&["splitCaption"]),
    MergeCaptions => Op(&["mergeCaptions"]),
    Speed => Command("SpeedDuration"),
    Reverse => Command("ReverseClip"),
    AudioGain => Command("AudioGain"),
    RemoveSilences => Command("RemoveSilences"),
    RemoveFillerWords => Command("RemoveFillerWords"),
    PunchInCuts => Command("PunchInCuts"),
    FitMusicToLength => Command("FitMusicToLength"),
    TimeRemapping => Command("ToggleTimeRemapping"),
    Label => Missing("the label color of a clip has no operation"),
    SaveAsPreset | SaveTitleBlock => Missing("presets can be applied, not saved"),
    MakeGraphic => Op(&["addGraphic"]),
    NewColorMatte => Missing("a color matte has no operation"),
    NewAdjustmentLayer => Op(&["addAdjustmentLayer"]),
    SaveTemplate => Command("SaveAsTemplate"),
    ToggleZones => Command("ToggleAnimationZones"),
    SpeedRamp => Command("SpeedRampPreset"),
    ExtendToSequenceEnd => Command("ExtendToSequenceEnd"),
    TogglePlaceSequencesAsClips => MODE,
});

answers!(MONITOR_MENU, monitor_answer, ProgramMenuAction {
    Command => ViewOnly("runs an editor command, which has its own row"),
    AddMask => Op(&["addMask"]),
    AddPictureMask | AddColorRangeMask | DeleteMasks | SetSubjectMaskEdges =>
        Missing("only ellipse and rectangle masks can be added, none changed or removed"),
});

/// Every gap of 31 Dec 2026 that is still open, as `<table> <command>`. It only gets shorter: a new command brings its
/// operation (or `ViewOnly`), it does not go in here.
const OPEN_GAPS: &[&str] = &[
    "command EditMarker",
    "command ClearMarker",
    "command ClearAllMarkers",
    "command Bleep",
    "command NewTone",
    "command ToneSettings",
    "command PasteInsert",
    "command MoveClipLeft",
    "command MoveClipRight",
    "command Group",
    "command Ungroup",
    "command Bundle",
    "command Unbundle",
    "command MakeSubclip",
    "command JoinCuts",
    "command ExtendToSequenceEnd",
    "command ToggleAnimationZones",
    "command DeleteProjectItems",
    "command ReverseClip",
    "command ToggleTimeRemapping",
    "command RemoveTimeRemapping",
    "command AddSpeedPoint",
    "command SpeedRampPreset",
    "command AddFrameHold",
    "command InsertFrameHold",
    "command NewProject",
    "command SaveCopy",
    "command Revert",
    "command CloseProject",
    "command ProjectNotes",
    "command AutoDuck",
    "command ProjectLiveDucking",
    "command AddBeatMarkers",
    "command AddMarkersOnDownbeats",
    "command CutToBeats",
    "command SnapToBeats",
    "command FitMusicToLength",
    "command CheckCuts",
    "command AutoReframe",
    "command Anonymize",
    "command Stabilize",
    "command FindSceneChanges",
    "command MatchColorToClip",
    "command AddSubjectMask",
    "command WhooshAtCuts",
    "command Voiceover",
    "command ReviewProposedCuts",
    "command AcceptProposedCuts",
    "command RejectProposedCuts",
    "command AcceptProposedCutAtPlayhead",
    "command RejectProposedCutAtPlayhead",
    "command TagDialogue",
    "command TagMusic",
    "command TagSFX",
    "command CreateAnglesClip",
    "command SwitchAngle",
    "command FitBlurredFill",
    "command FitCard",
    "command RemoveBlurredFill",
    "command InsertSpacer",
    "command SetAttachPoint",
    "command PasteAttached",
    "command AttachBacktimed",
    "command CreateStoryline",
    "command StorylineRippleDelete",
    "command SetPosterFrame",
    "command ClearPosterFrame",
    "command RemoveEmptyTracks",
    "command DeleteTrack",
    "command ImportTimeline",
    "command ExportEDL",
    "command ExportFCPXML",
    "command ExportFinalCutXML",
    "command ExportOpenTimelineIO",
    "command ImportLottie",
    "command ImportMotionGraphicsTemplate",
    "command ImportPremierePresets",
    "command ImportProject",
    "project NewColorMatte",
    "project Rename",
    "project ReplaceMedia",
    "project LocateMedia",
    "project SetDeinterlace",
    "project SetLabel",
    "project SetAudioChannels",
    "project ClearUsedMedia",
    "project ExtractAudio",
    "project ConformToConstantFrameRate",
    "timeline Rename",
    "timeline AddClipMarker",
    "timeline UseTake",
    "timeline Label",
    "timeline SaveAsPreset",
    "timeline SaveTitleBlock",
    "timeline NewColorMatte",
    "monitor AddPictureMask",
    "monitor AddColorRangeMask",
    "monitor DeleteMasks",
    "monitor SetSubjectMaskEdges",
];

fn tables() -> [(&'static str, &'static [(&'static str, Answer)]); 4] {
    [("command", EDITOR), ("project", PROJECT_MENU), ("timeline", TIMELINE_MENU), ("monitor", MONITOR_MENU)]
}

#[test]
fn every_answer_names_something_the_api_has() {
    for (table, rows) in tables() {
        for (name, answer) in rows {
            match answer {
                Op(ops) => {
                    assert!(!ops.is_empty(), "{table} {name}: no operation");
                    for op in *ops {
                        assert!(EditOperation::ALL_NAMES.contains(op), "{table} {name}: no operation {op}");
                    }
                }
                Call(path) => assert!(ENDPOINTS.iter().any(|e| e.path == *path), "{table} {name}: no endpoint {path}"),
                Command(c) => assert!(EDITOR.iter().any(|(n, _)| n == c), "{table} {name}: no command {c}"),
                ViewOnly(why) | Missing(why) => assert!(!why.trim().is_empty(), "{table} {name}: no reason"),
            }
        }
    }
}

#[test]
fn the_open_gaps_are_the_written_ones_and_only_shrink() {
    let missing: Vec<String> = tables()
        .into_iter()
        .flat_map(|(t, rows)| {
            rows.iter().filter(|(_, a)| matches!(a, Missing(_))).map(move |(n, _)| format!("{t} {n}"))
        })
        .collect();
    let new: Vec<&String> = missing.iter().filter(|m| !OPEN_GAPS.contains(&m.as_str())).collect();
    assert!(new.is_empty(), "commands without an API answer; give them an operation: {new:?}");
    let closed: Vec<&&str> = OPEN_GAPS.iter().filter(|g| !missing.iter().any(|m| m == **g)).collect();
    assert!(closed.is_empty(), "these gaps are closed, take them off OPEN_GAPS: {closed:?}");
}
