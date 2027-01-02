use crate::action_wire::{
    self, ParsedActPayload, WireDecodeError, decode_button, decode_coordinates, decode_options,
    decode_payload,
};
pub use crate::action_wire::{CoordinateUnit, to_virtual_pixels};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use deskdive_core::{
    Action, ActionSequence, CoordinateSpace, EncodedResult, MouseButton, NormalizedPoint,
    ObservationRef, PixelRect, PostActionMode, SemanticAction, Target, ToolCodec, ToolDefinition,
    ToolDefinitions, ToolResult, TurnContent, TurnToolCall,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use thiserror::Error;

const BASE64_DECODE: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true),
);

/// Encodes arbitrary bytes into standard RFC 4648 base64.
pub fn encode_base64(input: &[u8]) -> String {
    STANDARD.encode(input)
}

/// Decodes standard or URL-safe base64 (ignoring ASCII whitespace) into raw bytes.
pub fn decode_base64(input: &str) -> Result<Vec<u8>, ToolDecodeError> {
    let mut normalized = String::with_capacity(input.len());
    let mut padding = 0usize;
    let mut count = 0usize;
    for b in input.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            padding += 1;
            normalized.push('=');
        } else {
            if padding > 0 {
                return Err(ToolDecodeError::InvalidParameter(
                    "unexpected base64 character after padding".to_string(),
                ));
            }
            normalized.push(match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' => b as char,
                b'+' | b'-' => '+',
                b'/' | b'_' => '/',
                _ => {
                    return Err(ToolDecodeError::InvalidParameter(format!(
                        "invalid base64 byte: 0x{b:02x}"
                    )));
                }
            });
        }
        count += 1;
        if count == 4 {
            count = 0;
            padding = 0;
        }
    }
    BASE64_DECODE
        .decode(normalized)
        .map_err(|err| ToolDecodeError::InvalidParameter(format!("invalid base64: {err}")))
}

/// Errors produced during tool-call decoding or coordinate normalization.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ToolDecodeError {
    #[error("invalid JSON tool arguments: {0}")]
    InvalidJson(String),
    #[error("invalid XML tool tag: {0}")]
    InvalidXml(String),
    #[error("missing required field `{0}`")]
    MissingField(String),
    #[error("invalid action parameter: {0}")]
    InvalidParameter(String),
    #[error("coordinate out of bounds: {0}")]
    CoordinateOutOfBounds(String),
}

impl From<WireDecodeError> for ToolDecodeError {
    fn from(error: WireDecodeError) -> Self {
        match error {
            WireDecodeError::Missing(key) => Self::MissingField(key.to_owned()),
            WireDecodeError::Bounds(reason) => Self::CoordinateOutOfBounds(reason),
            WireDecodeError::Invalid(reason) => Self::InvalidParameter(reason),
            other => Self::InvalidParameter(other.to_string()),
        }
    }
}

/// Observe query decoded from `desktop_observe`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObserveQuery {
    pub monitor_id: Option<String>,
    pub include_image: bool,
    pub task_reference: Option<String>,
    pub roi: Option<PixelRect>,
    pub max_size: Option<[u32; 2]>,
}

/// Decoded canonical proposal payload ready for `Owner` admission.
#[derive(Clone, Debug, PartialEq)]
pub enum DecodedPayload {
    Action(Action),
    Sequence(ActionSequence),
    Semantic(SemanticAction),
    Observe(ObserveQuery),
}

/// A decoded, protocol-confirmed tool proposal (moment 1 before `Owner` admission).
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedProposal {
    pub call_id: String,
    pub index: Option<usize>,
    pub raw_name: String,
    pub payload: DecodedPayload,
    pub post_action: PostActionMode,
    pub return_observation: bool,
}

/// Separated three-part output from decoding model deltas or completed turns.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DecodedOutput {
    pub speech_text: String,
    pub visible_text: String,
    pub reasoning_text: String,
    pub proposals: Vec<DecodedProposal>,
    pub decode_errors: Vec<(String, String)>,
}

/// Normalizes raw coordinates into full-source `0.0..=1.0` bounds.
///
/// `CoordinateSpace::SourceNormalized` ALWAYS maps against full source bounds
/// (`view.transform`), ignoring any active `view.roi` crop.
/// `CoordinateSpace::ViewNormalized` maps against the cropped `view.roi` bounds
/// (or full bounds if `roi` is `None`) and projects back onto full source bounds.
pub fn normalize_point(
    view: &ObservationRef,
    space: CoordinateSpace,
    unit: CoordinateUnit,
    raw_x: f64,
    raw_y: f64,
    _is_int_pair: bool,
) -> Result<NormalizedPoint, ToolDecodeError> {
    Ok(action_wire::normalize_point(
        view, space, unit, raw_x, raw_y,
    )?)
}

/// Grammar family selected for [`IncrementalToolDecoder`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodecGrammar {
    Json,
    XmlTag,
}

/// Structured JSON function-calling codec (OpenAI / DeepSeek / Qwen / Gemini / Anthropic).
#[derive(Clone, Debug, Default)]
pub struct JsonToolCodec;

/// XML / tagged coordinate codec for VLMs emitting `<tool_call>`, `<click>`, `<point>`, `<box>`, `<speech>`.
#[derive(Clone, Debug, Default)]
pub struct XmlTagCodec;

fn shared_tool_definitions() -> ToolDefinitions {
    ToolDefinitions(vec![
        ToolDefinition {
            name: "desktop_act".to_string(),
            description: "Execute a desktop action, timed update block, semantic action, or guarded workflow using full-source normalized coordinates (0.0..=1.0 or 0..=1000).".to_string(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "coordinates": {
                        "description": "Optional coordinate space; omit for default \"source_normalized\", or pass {\"view_normalized\": observation_id}. Do NOT put x/y coordinates here."
                    },
                    "action": {
                        "type": "object",
                        "description": "Elementary desktop action object using \"kind\" and normalized 0.0..=1.0 (or 0..=1000) coordinates: {\"kind\":\"click\",\"x\":0.5,\"y\":0.5,\"button\":\"left\",\"count\":1}, {\"kind\":\"move\",\"x\":0.5,\"y\":0.5}, {\"kind\":\"drag\",\"from\":{\"x\":0.2,\"y\":0.2},\"to\":{\"x\":0.6,\"y\":0.6}}, {\"kind\":\"scroll\",\"x\":0.5,\"y\":0.5,\"delta\":3} (positive delta scrolls DOWN, negative delta scrolls UP), {\"kind\":\"text\",\"text\":\"hello\"} (types into the currently focused element; click the target input field first), {\"kind\":\"key\",\"chord\":[\"Enter\"]}, {\"kind\":\"wait\",\"ms\":300}, {\"kind\":\"release_all\"}. For guidance overlays ONLY (Guide mode or --hud), pass exactly one shape key: circle ({center:{x,y},radius_px}), box ({bounds:{x,y,width,height}}), normalized_rect ({top_left,bottom_right}), arrow ({from,to}), or label ({at,text})."
                    },
                    "update": {
                        "type": "object",
                        "description": "Update payload: { ready, block, or semantic_action }"
                    },
                    "workflow": {
                        "type": "object",
                        "description": "Bounded multi-step guarded workflow (1..=12 steps)"
                    },
                    "post_action": { "type": "string", "enum": ["automatic", "client_managed"] },
                    "return_observation": {
                        "type": "boolean",
                        "description": "Set true to explicitly request an updated screenshot after the action (automatic post-action capture is default)."
                    }
                }
            }),
        },
        ToolDefinition {
            name: "desktop_observe".to_string(),
            description: "Capture a fresh desktop screenshot or query UI semantics.".to_string(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "monitor_id": { "type": "string" },
                    "include_image": { "type": "boolean" },
                    "task_reference": { "type": "string" },
                    "roi": {
                        "type": "object",
                        "properties": {
                            "x": { "type": "integer" },
                            "y": { "type": "integer" },
                            "width": { "type": "integer" },
                            "height": { "type": "integer" }
                        }
                    },
                    "max_size": {
                        "type": "array",
                        "items": { "type": "integer" },
                        "minItems": 2,
                        "maxItems": 2
                    }
                }
            }),
        },
    ])
}

fn encode_tool_result_shared(result: &ToolResult) -> EncodedResult {
    let obs_id = result.observation.as_ref().map(|o| o.id);
    let scene_rev = result.observation.as_ref().map(|o| o.scene_revision);
    let roi = result.observation.as_ref().and_then(|o| o.roi);
    let payload = json!({
        "call_id": result.call_id,
        "effect_id": result.effect_id.map(|id| id.0),
        "ok": result.ok,
        "summary": result.summary,
        "disposition": result.disposition,
        "observation_id": obs_id,
        "scene_revision": scene_rev,
        "roi": roi,
    });
    let mut content = vec![TurnContent::Text(payload.to_string())];
    if let Some(obs) = &result.observation
        && let Some(encoded) = &obs.encoded
    {
        content.push(TurnContent::Image(encoded.clone()));
    }
    EncodedResult {
        call_id: result.call_id.clone(),
        content,
        json_payload: payload,
    }
}

macro_rules! impl_tool_codec {
    ($codec:ident, $grammar:ident) => {
        impl $codec {
            pub fn new() -> Self {
                Self
            }
        }

        impl ToolCodec for $codec {
            type Decoder = IncrementalToolDecoder;

            fn definitions(&self) -> ToolDefinitions {
                shared_tool_definitions()
            }

            fn decoder(&self, view: ObservationRef) -> Self::Decoder {
                IncrementalToolDecoder::new(CodecGrammar::$grammar, view)
            }

            fn encode_result(&self, result: &ToolResult) -> EncodedResult {
                encode_tool_result_shared(result)
            }
        }
    };
}

impl_tool_codec!(JsonToolCodec, Json);
impl_tool_codec!(XmlTagCodec, XmlTag);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TagMode {
    Text,
    Speech,
    Think,
    ToolCall,
    ActionTag,
}

/// Incremental decoder separating speech, visible reply, reasoning, and tool proposals.
#[derive(Clone, Debug)]
pub struct IncrementalToolDecoder {
    grammar: CodecGrammar,
    view: ObservationRef,
    text_buffer: String,
    mode: TagMode,
    active_close_tag: &'static str,
    tag_content_buf: String,
    tool_calls: BTreeMap<usize, TurnToolCall>,
    cancelled_ids: HashSet<String>,
    inline_proposals: Vec<Result<DecodedProposal, ToolDecodeError>>,
    next_inline_id: u64,
    total_speech: String,
    total_visible: String,
    total_reasoning: String,
}

pub(crate) fn accumulate_tool_call(
    calls: &mut BTreeMap<usize, TurnToolCall>,
    index: usize,
    id: Option<&str>,
    name: Option<&str>,
    delta: &str,
) {
    let entry = calls.entry(index).or_insert_with(|| TurnToolCall {
        index: Some(index),
        id: format!("call_{index}"),
        name: String::new(),
        arguments: String::new(),
    });
    if let Some(id) = id.filter(|s| !s.is_empty()) {
        id.clone_into(&mut entry.id);
    }
    if let Some(name) = name.filter(|s| !s.is_empty()) {
        name.clone_into(&mut entry.name);
    }
    entry.arguments.push_str(delta);
}

impl IncrementalToolDecoder {
    pub fn new(grammar: CodecGrammar, view: ObservationRef) -> Self {
        Self {
            grammar,
            view,
            text_buffer: String::new(),
            mode: TagMode::Text,
            active_close_tag: "",
            tag_content_buf: String::new(),
            tool_calls: BTreeMap::new(),
            cancelled_ids: HashSet::new(),
            inline_proposals: Vec::new(),
            next_inline_id: 1,
            total_speech: String::new(),
            total_visible: String::new(),
            total_reasoning: String::new(),
        }
    }

    /// Accumulates a streamed structured tool-call delta keyed by stream `index`.
    pub fn push_tool_delta(
        &mut self,
        index: usize,
        id: Option<&str>,
        name: Option<&str>,
        arguments_delta: &str,
    ) {
        accumulate_tool_call(&mut self.tool_calls, index, id, name, arguments_delta);
    }

    /// Marks a tool call ID as cancelled so completion never yields an executable proposal.
    pub fn cancel_tool_call(&mut self, call_id: &str) {
        self.cancelled_ids.insert(call_id.to_string());
    }

    /// Incrementally separates incoming model text deltas without leaking raw tool/think tags.
    pub fn push_text_delta(&mut self, delta: &str) -> DecodedOutput {
        self.text_buffer.push_str(delta);
        self.drain_text_buffer(false)
    }

    /// A complete call supersedes its partial deltas for both decoding and history.
    pub fn confirm_tool_call(&mut self, mut call: TurnToolCall) {
        let index = call.index.unwrap_or(self.tool_calls.len());
        if call.id.is_empty() {
            call.id = format!("call_{index}");
        }
        self.tool_calls.insert(index, call);
    }

    fn finish_calls(
        &mut self,
        mut on_error: impl FnMut(String, ToolDecodeError),
    ) -> (DecodedOutput, Vec<TurnToolCall>) {
        let mut output = self.drain_text_buffer(true);
        let calls: Vec<_> = std::mem::take(&mut self.tool_calls)
            .into_values()
            .filter(|tc| !self.cancelled_ids.contains(&tc.id))
            .collect();
        let structured = calls.iter().map(|tc| {
            let text = tc.arguments.trim();
            let text = if text.is_empty() { "{}" } else { text };
            let proposal = serde_json::from_str(text)
                .map_err(|e| ToolDecodeError::InvalidJson(format!("{e}: {text}")))
                .and_then(|args| {
                    decode_json_tool_call(&self.view, tc.id.clone(), tc.index, &tc.name, &args)
                });
            (tc.id.clone(), proposal)
        });
        let inline = std::mem::take(&mut self.inline_proposals)
            .into_iter()
            .enumerate()
            .map(|(i, p)| (format!("inline_err_{i}"), p));
        for (id, proposal) in structured.chain(inline) {
            match proposal {
                Ok(p) => output.proposals.push(p),
                Err(e) => on_error(id, e),
            }
        }
        (output, calls)
    }

    pub fn finish(&mut self) -> Result<DecodedOutput, ToolDecodeError> {
        let mut first = None;
        let (out, _) = self.finish_calls(|_, e| {
            first.get_or_insert(e);
        });
        first.map_or(Ok(out), Err)
    }

    fn collect_calls(&mut self) -> (DecodedOutput, Vec<TurnToolCall>) {
        let mut errors = Vec::new();
        let (mut out, calls) = self.finish_calls(|id, e| errors.push((id, e.to_string())));
        out.decode_errors.extend(errors);
        (out, calls)
    }

    /// Consume a complete turn, retaining original tool calls for the next request.
    pub fn finish_turn(mut self) -> (DecodedOutput, Vec<TurnToolCall>) {
        let (mut out, calls) = self.collect_calls();
        out.speech_text = self.total_speech;
        out.visible_text = self.total_visible;
        out.reasoning_text = self.total_reasoning;
        (out, calls)
    }

    /// Returns accumulated visible/speech/reasoning text collected so far.
    pub fn accumulated_text(&self) -> (&str, &str, &str) {
        (
            &self.total_speech,
            &self.total_visible,
            &self.total_reasoning,
        )
    }

    fn drain_text_buffer(&mut self, flush: bool) -> DecodedOutput {
        let mut out = DecodedOutput::default();
        const OPEN_TAGS: &[(&str, TagMode, &str)] = &[
            ("<speech>", TagMode::Speech, "</speech>"),
            ("<voice>", TagMode::Speech, "</voice>"),
            ("<think>", TagMode::Think, "</think>"),
            ("<tool_call>", TagMode::ToolCall, "</tool_call>"),
            ("<action>", TagMode::ActionTag, "</action>"),
        ];

        loop {
            if self.mode == TagMode::Text {
                // Check for self-closing or inline XML action tags in XmlTag mode, e.g. <click .../>
                if let Some(lt_pos) = self.text_buffer.find('<') {
                    let prefix = self.text_buffer[..lt_pos].to_string();
                    if !prefix.is_empty() {
                        out.visible_text.push_str(&prefix);
                        out.speech_text.push_str(&prefix);
                        self.total_visible.push_str(&prefix);
                        self.total_speech.push_str(&prefix);
                    }
                    self.text_buffer.drain(..lt_pos);

                    // Match known opening tags
                    let mut matched_open = None;
                    for &(open, mode, close) in OPEN_TAGS {
                        if self.text_buffer.starts_with(open) {
                            matched_open = Some((open.len(), mode, close));
                            break;
                        }
                    }
                    if let Some((len, mode, close)) = matched_open {
                        self.text_buffer.drain(..len);
                        self.mode = mode;
                        self.active_close_tag = close;
                        self.tag_content_buf.clear();
                        continue;
                    }

                    // Self-closing <click .../> or <move .../> or <point .../> or <box .../>
                    if self.grammar == CodecGrammar::XmlTag
                        && let Some(gt_pos) = self.text_buffer.find('>')
                    {
                        let tag_slice = self.text_buffer[..=gt_pos].to_string();
                        if let Some(prop) = self.try_parse_inline_xml_tag(&tag_slice) {
                            self.inline_proposals.push(prop);
                            self.text_buffer.drain(..=gt_pos);
                            continue;
                        }
                    }

                    // Hold partial `<...` prefix if not flushing and it could start a known tag
                    if !flush
                        && (OPEN_TAGS
                            .iter()
                            .any(|(open, _, _)| open.starts_with(&self.text_buffer))
                            || (self.grammar == CodecGrammar::XmlTag
                                && !self.text_buffer.contains('>')))
                    {
                        break;
                    }

                    // Otherwise literal `<` text
                    let ch = self.text_buffer.remove(0);
                    out.visible_text.push(ch);
                    out.speech_text.push(ch);
                    self.total_visible.push(ch);
                    self.total_speech.push(ch);
                } else {
                    let rest = std::mem::take(&mut self.text_buffer);
                    if !rest.is_empty() {
                        out.visible_text.push_str(&rest);
                        out.speech_text.push_str(&rest);
                        self.total_visible.push_str(&rest);
                        self.total_speech.push_str(&rest);
                    }
                    break;
                }
            } else if let Some(close_pos) = self.text_buffer.find(self.active_close_tag) {
                let inner_tail = self.text_buffer[..close_pos].to_string();
                self.tag_content_buf.push_str(&inner_tail);
                self.text_buffer
                    .drain(..close_pos + self.active_close_tag.len());

                let captured = std::mem::take(&mut self.tag_content_buf);
                let finished_mode = self.mode;
                self.mode = TagMode::Text;
                self.active_close_tag = "";

                match finished_mode {
                    TagMode::Speech => {
                        out.speech_text.push_str(&captured);
                        self.total_speech.push_str(&captured);
                    }
                    TagMode::Think => {
                        out.reasoning_text.push_str(&captured);
                        self.total_reasoning.push_str(&captured);
                    }
                    TagMode::ToolCall | TagMode::ActionTag => {
                        let proposal = self.parse_inline_tool_block(&captured);
                        self.inline_proposals.push(proposal);
                    }
                    TagMode::Text => {}
                }
            } else {
                // Keep enough trailing bytes to detect split close tags like `</tool_call>`
                let keep = if flush {
                    0
                } else {
                    self.active_close_tag.len().saturating_sub(1)
                };
                if self.text_buffer.len() > keep {
                    let mut split_at = self.text_buffer.len() - keep;
                    while split_at > 0 && !self.text_buffer.is_char_boundary(split_at) {
                        split_at -= 1;
                    }
                    let chunk = self.text_buffer[..split_at].to_string();
                    self.text_buffer.drain(..split_at);
                    match self.mode {
                        TagMode::Speech => {
                            out.speech_text.push_str(&chunk);
                            self.total_speech.push_str(&chunk);
                        }
                        TagMode::Think => {
                            out.reasoning_text.push_str(&chunk);
                            self.total_reasoning.push_str(&chunk);
                        }
                        TagMode::ToolCall | TagMode::ActionTag => {
                            self.tag_content_buf.push_str(&chunk);
                        }
                        TagMode::Text => {}
                    }
                }
                if flush {
                    let leftover = std::mem::take(&mut self.tag_content_buf);
                    if self.mode == TagMode::Speech {
                        out.speech_text.push_str(&leftover);
                        self.total_speech.push_str(&leftover);
                    } else if self.mode == TagMode::Think {
                        out.reasoning_text.push_str(&leftover);
                        self.total_reasoning.push_str(&leftover);
                    }
                    self.mode = TagMode::Text;
                }
                break;
            }
        }

        out
    }

    fn alloc_inline_call_id(&mut self) -> String {
        let id = format!("inline_{}", self.next_inline_id);
        self.next_inline_id += 1;
        id
    }

    fn parse_inline_tool_block(&mut self, raw: &str) -> Result<DecodedProposal, ToolDecodeError> {
        let trimmed = raw.trim();
        let call_id = self.alloc_inline_call_id();
        if trimmed.starts_with('{') {
            let val: Value = serde_json::from_str(trimmed)
                .map_err(|e| ToolDecodeError::InvalidJson(format!("{e}: {trimmed}")))?;
            let name = val
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("desktop_act");
            let args = val.get("arguments").unwrap_or(&val);
            return decode_json_tool_call(&self.view, call_id, None, name, args);
        }
        parse_xml_action_expr(&self.view, call_id, trimmed)
    }

    fn try_parse_inline_xml_tag(
        &mut self,
        tag: &str,
    ) -> Option<Result<DecodedProposal, ToolDecodeError>> {
        let call_id = format!("inline_{}", self.next_inline_id);
        let proposal = parse_xml_self_closing_tag(&self.view, call_id, tag).transpose()?;
        self.next_inline_id += 1;
        Some(proposal)
    }
}

fn decode_json_tool_call(
    view: &ObservationRef,
    call_id: String,
    index: Option<usize>,
    raw_name: &str,
    args: &Value,
) -> Result<DecodedProposal, ToolDecodeError> {
    if !matches!(raw_name, "desktop_observe" | "desktop_act") {
        return Err(ToolDecodeError::InvalidParameter(format!(
            "unknown tool {raw_name:?}"
        )));
    }
    if !args.is_object() {
        return Err(ToolDecodeError::InvalidParameter(
            "expected an arguments object".into(),
        ));
    }
    let (post_action, return_observation) = decode_options(args)?;
    let payload = if raw_name == "desktop_observe" {
        let roi = args
            .get("roi")
            .filter(|v| !v.is_null())
            .map(action_wire::decode_pixel_rect)
            .transpose()?;
        let max_size = args.get("max_size").and_then(|m| {
            let arr = m.as_array()?;
            if arr.len() == 2 {
                Some([arr[0].as_u64()? as u32, arr[1].as_u64()? as u32])
            } else {
                None
            }
        });
        DecodedPayload::Observe(ObserveQuery {
            monitor_id: args
                .get("monitor_id")
                .and_then(Value::as_str)
                .map(str::to_string),
            include_image: args
                .get("include_image")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            task_reference: args
                .get("task_reference")
                .and_then(Value::as_str)
                .map(str::to_string),
            roi,
            max_size,
        })
    } else {
        let space = decode_coordinates(args.get("coordinates"))?;
        match decode_payload(view, space, args)? {
            ParsedActPayload::Action(action) => DecodedPayload::Action(action),
            ParsedActPayload::Sequence(seq) => DecodedPayload::Sequence(seq),
            ParsedActPayload::Semantic(semantic) => DecodedPayload::Semantic(semantic),
        }
    };
    Ok(DecodedProposal {
        call_id,
        index,
        raw_name: raw_name.to_string(),
        payload,
        post_action,
        return_observation,
    })
}

fn parse_xml_attr<'a>(tag: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("{key}=\"");
    if let Some(pos) = tag.find(&needle) {
        let rest = &tag[pos + needle.len()..];
        if let Some(end) = rest.find('"') {
            return Some(&rest[..end]);
        }
    }
    let sq = format!("{key}='");
    if let Some(pos) = tag.find(&sq) {
        let rest = &tag[pos + sq.len()..];
        if let Some(end) = rest.find('\'') {
            return Some(&rest[..end]);
        }
    }
    None
}

fn parse_xml_num(s: &str) -> Result<f64, ToolDecodeError> {
    let trimmed = s.trim();
    trimmed
        .parse()
        .map_err(|_| ToolDecodeError::InvalidXml(format!("invalid number `{trimmed}`")))
}

fn parse_xml_self_closing_tag(
    view: &ObservationRef,
    call_id: String,
    tag: &str,
) -> Result<Option<DecodedProposal>, ToolDecodeError> {
    let trimmed = tag.trim();
    if !trimmed.starts_with('<') || !trimmed.ends_with("/>") {
        return Ok(None);
    }
    let inner = trimmed[1..trimmed.len() - 2].trim();
    let op = inner.split_whitespace().next().unwrap_or("");
    let space = match parse_xml_attr(inner, "coordinates") {
        Some("view_normalized") => CoordinateSpace::ViewNormalized {
            view_id: view.observation_id,
        },
        _ => CoordinateSpace::SourceNormalized,
    };
    let action = match op {
        "click" | "move" | "point" => {
            let x_str = parse_xml_attr(inner, "x")
                .ok_or_else(|| ToolDecodeError::InvalidXml("missing x attr".to_string()))?;
            let y_str = parse_xml_attr(inner, "y")
                .ok_or_else(|| ToolDecodeError::InvalidXml("missing y attr".to_string()))?;
            let x = parse_xml_num(x_str)?;
            let y = parse_xml_num(y_str)?;
            let pt = action_wire::normalize_point(view, space, CoordinateUnit::Auto, x, y)?;
            if op == "move" {
                Action::Move {
                    target: Target::Point(pt),
                }
            } else {
                let button = decode_button(parse_xml_attr(inner, "button"))?;
                let count = parse_xml_attr(inner, "count")
                    .and_then(|s| s.parse::<u8>().ok())
                    .unwrap_or(1);
                Action::Click {
                    target: Target::Point(pt),
                    button,
                    count,
                }
            }
        }
        "text" => {
            let value = parse_xml_attr(inner, "value")
                .ok_or_else(|| ToolDecodeError::InvalidXml("missing value attr".to_string()))?;
            Action::Text {
                value: value.to_string(),
            }
        }
        "release" => Action::Release,
        "release_all" => Action::ReleaseAll,
        _ => return Ok(None),
    };
    Ok(Some(DecodedProposal {
        call_id,
        index: None,
        raw_name: op.to_string(),
        payload: DecodedPayload::Action(action),
        post_action: PostActionMode::Automatic,
        return_observation: false,
    }))
}

fn parse_xml_action_expr(
    view: &ObservationRef,
    call_id: String,
    body: &str,
) -> Result<DecodedProposal, ToolDecodeError> {
    if let Some(prop) = parse_xml_self_closing_tag(view, call_id.clone(), body)? {
        return Ok(prop);
    }
    // Support simple `<point>x,y</point>` or `click(x, y)` inside `<action>...</action>`
    let clean = body.trim();
    if let Some(inner) = clean
        .strip_prefix("<point>")
        .and_then(|s| s.strip_suffix("</point>"))
        && let Some((xs, ys)) = inner.split_once(',')
    {
        let x = parse_xml_num(xs)?;
        let y = parse_xml_num(ys)?;
        let pt = action_wire::normalize_point(
            view,
            CoordinateSpace::SourceNormalized,
            CoordinateUnit::Auto,
            x,
            y,
        )?;
        return Ok(DecodedProposal {
            call_id,
            index: None,
            raw_name: "click".to_string(),
            payload: DecodedPayload::Action(Action::Click {
                target: Target::Point(pt),
                button: MouseButton::Left,
                count: 1,
            }),
            post_action: PostActionMode::Automatic,
            return_observation: false,
        });
    }
    Err(ToolDecodeError::InvalidXml(format!(
        "unrecognized action block `{clean}`"
    )))
}
