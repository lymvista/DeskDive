use deskdive_core::{
    Action, ActionSequence, CoordinateSpace, EncodedResult, HoldInputs, MouseButton,
    NormalizedPoint, ObservationRef, OverlayShape, PixelRect, PostActionMode, SemanticAction,
    SemanticIntent, StepTiming, Target, ToolCodec, ToolDefinition, ToolDefinitions, ToolResult,
    TurnContent, WORKFLOW_DEADLINE_SECS,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::time::Duration;
use thiserror::Error;

const B64_ALPHA: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Encodes arbitrary bytes into standard RFC 4648 base64 without extra crate dependencies.
pub fn encode_base64(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let (chunks, rem) = input.as_chunks::<3>();
    for chunk in chunks {
        let n = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | (chunk[2] as u32);
        out.push(B64_ALPHA[((n >> 18) & 0x3f) as usize] as char);
        out.push(B64_ALPHA[((n >> 12) & 0x3f) as usize] as char);
        out.push(B64_ALPHA[((n >> 6) & 0x3f) as usize] as char);
        out.push(B64_ALPHA[(n & 0x3f) as usize] as char);
    }
    match rem.len() {
        1 => {
            let n = (rem[0] as u32) << 16;
            out.push(B64_ALPHA[((n >> 18) & 0x3f) as usize] as char);
            out.push(B64_ALPHA[((n >> 12) & 0x3f) as usize] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let n = ((rem[0] as u32) << 16) | ((rem[1] as u32) << 8);
            out.push(B64_ALPHA[((n >> 18) & 0x3f) as usize] as char);
            out.push(B64_ALPHA[((n >> 12) & 0x3f) as usize] as char);
            out.push(B64_ALPHA[((n >> 6) & 0x3f) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

/// Decodes standard or URL-safe base64 (ignoring ASCII whitespace) into raw bytes.
pub fn decode_base64(input: &str) -> Result<Vec<u8>, ToolDecodeError> {
    let mut vals = [0u8; 4];
    let mut count = 0usize;
    let mut padding = 0usize;
    let mut out = Vec::with_capacity((input.len() / 4) * 3);

    for b in input.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            padding += 1;
            vals[count] = 0;
            count += 1;
        } else {
            if padding > 0 {
                return Err(ToolDecodeError::InvalidParameter(
                    "unexpected base64 character after padding".to_string(),
                ));
            }
            let v = match b {
                b'A'..=b'Z' => b - b'A',
                b'a'..=b'z' => b - b'a' + 26,
                b'0'..=b'9' => b - b'0' + 52,
                b'+' | b'-' => 62,
                b'/' | b'_' => 63,
                _ => {
                    return Err(ToolDecodeError::InvalidParameter(format!(
                        "invalid base64 byte: 0x{b:02x}"
                    )));
                }
            };
            vals[count] = v;
            count += 1;
        }

        if count == 4 {
            let n = (u32::from(vals[0]) << 18)
                | (u32::from(vals[1]) << 12)
                | (u32::from(vals[2]) << 6)
                | u32::from(vals[3]);
            out.push(((n >> 16) & 0xff) as u8);
            if padding < 2 {
                out.push(((n >> 8) & 0xff) as u8);
            }
            if padding == 0 {
                out.push((n & 0xff) as u8);
            }
            count = 0;
            padding = 0;
        }
    }

    if count != 0 {
        // Handle unpadded base64 tail gracefully
        while count < 4 {
            vals[count] = 0;
            padding += 1;
            count += 1;
        }
        let n = (u32::from(vals[0]) << 18)
            | (u32::from(vals[1]) << 12)
            | (u32::from(vals[2]) << 6)
            | u32::from(vals[3]);
        out.push(((n >> 16) & 0xff) as u8);
        if padding < 2 {
            out.push(((n >> 8) & 0xff) as u8);
        }
    }

    Ok(out)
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

/// Unit interpretation for raw coordinates before canonicalization.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CoordinateUnit {
    #[default]
    Auto,
    UnitNormalized,
    ThousandNormalized,
    Pixels,
    LogicalPoints,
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
    is_int_pair: bool,
) -> Result<NormalizedPoint, ToolDecodeError> {
    if !raw_x.is_finite() || !raw_y.is_finite() {
        return Err(ToolDecodeError::CoordinateOutOfBounds(
            "non-finite coordinate".to_string(),
        ));
    }

    let width = f64::from(view.transform.width.max(1));
    let height = f64::from(view.transform.height.max(1));
    let scale = if view.transform.scale_factor.is_finite() && view.transform.scale_factor > 0.0 {
        view.transform.scale_factor
    } else {
        1.0
    };

    // Integers are on the 0..=1000 grid only when one of them is above 1. JavaScript clients write
    // 1.0 as `1`, and the far edge must not become 1/1000.
    let thousand_pair = is_int_pair && (raw_x > 1.0 || raw_y > 1.0);

    let (nx, ny) = match space {
        CoordinateSpace::SourceNormalized => {
            // Ignore `view.roi` completely; always normalize against full source bounds.
            match unit {
                CoordinateUnit::UnitNormalized => (raw_x, raw_y),
                CoordinateUnit::ThousandNormalized => (raw_x / 1000.0, raw_y / 1000.0),
                CoordinateUnit::Pixels => (
                    (raw_x - f64::from(view.transform.virtual_x)) / width,
                    (raw_y - f64::from(view.transform.virtual_y)) / height,
                ),
                CoordinateUnit::LogicalPoints => {
                    ((raw_x * scale) / width, (raw_y * scale) / height)
                }
                CoordinateUnit::Auto => {
                    if !thousand_pair
                        && (0.0..=1.0).contains(&raw_x)
                        && (0.0..=1.0).contains(&raw_y)
                    {
                        (raw_x, raw_y)
                    } else if (0.0..=1000.0).contains(&raw_x) && (0.0..=1000.0).contains(&raw_y) {
                        (raw_x / 1000.0, raw_y / 1000.0)
                    } else {
                        return Err(ToolDecodeError::CoordinateOutOfBounds(format!(
                            "({raw_x}, {raw_y}) outside 0..=1 and 0..=1000"
                        )));
                    }
                }
            }
        }
        CoordinateSpace::ViewNormalized { .. } => {
            let (view_w, view_h, roi_x, roi_y) = match view.roi {
                Some(roi) => (
                    f64::from(roi.width.max(1)),
                    f64::from(roi.height.max(1)),
                    f64::from(roi.x),
                    f64::from(roi.y),
                ),
                None => (width, height, 0.0, 0.0),
            };
            let (vx, vy) = match unit {
                CoordinateUnit::UnitNormalized => (raw_x, raw_y),
                CoordinateUnit::ThousandNormalized => (raw_x / 1000.0, raw_y / 1000.0),
                CoordinateUnit::Pixels => (raw_x / view_w, raw_y / view_h),
                CoordinateUnit::LogicalPoints => {
                    ((raw_x * scale) / view_w, (raw_y * scale) / view_h)
                }
                CoordinateUnit::Auto => {
                    if !thousand_pair
                        && (0.0..=1.0).contains(&raw_x)
                        && (0.0..=1.0).contains(&raw_y)
                    {
                        (raw_x, raw_y)
                    } else if (0.0..=1000.0).contains(&raw_x) && (0.0..=1000.0).contains(&raw_y) {
                        (raw_x / 1000.0, raw_y / 1000.0)
                    } else {
                        return Err(ToolDecodeError::CoordinateOutOfBounds(format!(
                            "({raw_x}, {raw_y}) outside view 0..=1 and 0..=1000"
                        )));
                    }
                }
            };
            if !(0.0..=1.0).contains(&vx) || !(0.0..=1.0).contains(&vy) {
                return Err(ToolDecodeError::CoordinateOutOfBounds(format!(
                    "view coordinate ({vx}, {vy}) outside 0.0..=1.0"
                )));
            }
            let src_px_x = roi_x + vx * view_w;
            let src_px_y = roi_y + vy * view_h;
            (src_px_x / width, src_px_y / height)
        }
    };

    if !(0.0..=1.0).contains(&nx) || !(0.0..=1.0).contains(&ny) {
        return Err(ToolDecodeError::CoordinateOutOfBounds(format!(
            "normalized coordinate ({nx}, {ny}) outside 0.0..=1.0"
        )));
    }
    Ok(NormalizedPoint { x: nx, y: ny })
}

/// Converts a canonical `0.0..=1.0` full-source point into virtual-desktop pixels.
pub fn to_virtual_pixels(view: &ObservationRef, point: NormalizedPoint) -> (f64, f64) {
    let px_x = f64::from(view.transform.virtual_x) + point.x * f64::from(view.transform.width);
    let px_y = f64::from(view.transform.virtual_y) + point.y * f64::from(view.transform.height);
    (px_x, px_y)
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

impl JsonToolCodec {
    pub fn new() -> Self {
        Self
    }
}

/// XML / tagged coordinate codec for VLMs emitting `<tool_call>`, `<click>`, `<point>`, `<box>`, `<speech>`.
#[derive(Clone, Debug, Default)]
pub struct XmlTagCodec;

impl XmlTagCodec {
    pub fn new() -> Self {
        Self
    }
}

fn shared_tool_definitions() -> ToolDefinitions {
    ToolDefinitions(vec![
        ToolDefinition {
            name: "desktop_act".to_string(),
            description: "Execute a desktop action, timed update block, semantic action, or guarded workflow using full-source normalized coordinates (0.0..=1.0 or 0..=1000).".to_string(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "coordinates": {
                        "description": "Coordinate space: \"source_normalized\" (default) or {\"view_normalized\": observation_id}"
                    },
                    "action": {
                        "type": "object",
                        "description": "Single canonical action: { kind: move|click|drag|scroll|text|key|hold|release|release_all|wait|inspect|annotate, ... }"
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
                    "return_observation": { "type": "boolean" }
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
    let payload = json!({
        "call_id": result.call_id,
        "effect_id": result.effect_id.map(|id| id.0),
        "ok": result.ok,
        "summary": result.summary,
        "disposition": result.disposition,
        "observation_id": obs_id,
        "scene_revision": scene_rev,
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

impl ToolCodec for JsonToolCodec {
    type Decoder = IncrementalToolDecoder;

    fn definitions(&self) -> ToolDefinitions {
        shared_tool_definitions()
    }

    fn decoder(&self, view: ObservationRef) -> Self::Decoder {
        IncrementalToolDecoder::new(CodecGrammar::Json, view)
    }

    fn encode_result(&self, result: &ToolResult) -> EncodedResult {
        encode_tool_result_shared(result)
    }
}

impl ToolCodec for XmlTagCodec {
    type Decoder = IncrementalToolDecoder;

    fn definitions(&self) -> ToolDefinitions {
        shared_tool_definitions()
    }

    fn decoder(&self, view: ObservationRef) -> Self::Decoder {
        IncrementalToolDecoder::new(CodecGrammar::XmlTag, view)
    }

    fn encode_result(&self, result: &ToolResult) -> EncodedResult {
        encode_tool_result_shared(result)
    }
}

#[derive(Clone, Debug, Default)]
struct PartialToolCall {
    id: String,
    name: String,
    arguments: String,
}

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
    tool_calls: BTreeMap<usize, PartialToolCall>,
    cancelled_ids: HashSet<String>,
    inline_proposals: Vec<DecodedProposal>,
    next_inline_id: u64,
    total_speech: String,
    total_visible: String,
    total_reasoning: String,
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
        let entry = self.tool_calls.entry(index).or_default();
        if let Some(id) = id
            && !id.is_empty()
        {
            entry.id = id.to_string();
        }
        if let Some(name) = name
            && !name.is_empty()
        {
            entry.name = name.to_string();
        }
        if !arguments_delta.is_empty() {
            entry.arguments.push_str(arguments_delta);
        }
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

    /// Flushes remaining buffered text and parses all non-cancelled tool calls into canonical proposals.
    pub fn finish(&mut self) -> Result<DecodedOutput, ToolDecodeError> {
        let mut tail = self.drain_text_buffer(true);

        let tool_calls = std::mem::take(&mut self.tool_calls);
        for (idx, tc) in tool_calls {
            if !tc.id.is_empty() && self.cancelled_ids.contains(&tc.id) {
                continue;
            }
            let call_id = if tc.id.is_empty() {
                format!("call_{idx}")
            } else {
                tc.id
            };
            let args_str = if tc.arguments.trim().is_empty() {
                "{}"
            } else {
                tc.arguments.trim()
            };
            let args: Value = serde_json::from_str(args_str)
                .map_err(|e| ToolDecodeError::InvalidJson(format!("{e}: {args_str}")))?;
            let proposal = decode_json_tool_call(&self.view, call_id, Some(idx), &tc.name, &args)?;
            tail.proposals.push(proposal);
        }

        tail.proposals
            .extend(std::mem::take(&mut self.inline_proposals));
        Ok(tail)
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
                        if let Ok(prop) = self.parse_inline_tool_block(finished_mode, &captured) {
                            self.inline_proposals.push(prop);
                        }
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

    fn parse_inline_tool_block(
        &mut self,
        _mode: TagMode,
        raw: &str,
    ) -> Result<DecodedProposal, ToolDecodeError> {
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

    fn try_parse_inline_xml_tag(&mut self, tag: &str) -> Option<DecodedProposal> {
        let call_id = format!("inline_{}", self.next_inline_id);
        match parse_xml_self_closing_tag(&self.view, call_id, tag) {
            Ok(Some(prop)) => {
                self.next_inline_id += 1;
                Some(prop)
            }
            _ => None,
        }
    }
}

fn parse_coordinate_space(args: &Value) -> Result<CoordinateSpace, ToolDecodeError> {
    let Some(coords) = args.get("coordinates") else {
        return Ok(CoordinateSpace::SourceNormalized);
    };
    if let Some(s) = coords.as_str() {
        return match s {
            "source_normalized" => Ok(CoordinateSpace::SourceNormalized),
            _ => Err(ToolDecodeError::InvalidParameter(format!(
                "unsupported coordinate space `{s}`"
            ))),
        };
    }
    if let Some(view_id) = coords.get("view_normalized").and_then(Value::as_u64) {
        return Ok(CoordinateSpace::ViewNormalized { view_id });
    }
    Err(ToolDecodeError::InvalidParameter(
        "invalid `coordinates` value".to_string(),
    ))
}

fn extract_point_from_value(
    view: &ObservationRef,
    space: CoordinateSpace,
    val: &Value,
) -> Result<Target, ToolDecodeError> {
    if let Some(query) = val.as_str() {
        return Ok(Target::Query(query.to_string()));
    }
    if let Some(node_id) = val.as_u64() {
        return Ok(Target::Node(node_id));
    }
    if let Some(arr) = val.as_array()
        && arr.len() == 2
    {
        let (x, x_int) = json_num_and_int(&arr[0])?;
        let (y, y_int) = json_num_and_int(&arr[1])?;
        let pt = normalize_point(view, space, CoordinateUnit::Auto, x, y, x_int && y_int)?;
        return Ok(Target::Point(pt));
    }
    if let Some(obj) = val.as_object() {
        if let Some(q) = obj.get("query").and_then(Value::as_str) {
            return Ok(Target::Query(q.to_string()));
        }
        if let Some(n) = obj.get("node_id").and_then(Value::as_u64) {
            return Ok(Target::Node(n));
        }
        if let (Some(xv), Some(yv)) = (obj.get("x"), obj.get("y")) {
            let (x, x_int) = json_num_and_int(xv)?;
            let (y, y_int) = json_num_and_int(yv)?;
            let pt = normalize_point(view, space, CoordinateUnit::Auto, x, y, x_int && y_int)?;
            return Ok(Target::Point(pt));
        }
        if let Some(pt_val) = obj.get("point") {
            return extract_point_from_value(view, space, pt_val);
        }
    }
    Err(ToolDecodeError::InvalidParameter(
        "expected point [x, y], {x, y}, query, or node_id".to_string(),
    ))
}

fn json_num_and_int(v: &Value) -> Result<(f64, bool), ToolDecodeError> {
    let Some(num) = v.as_number() else {
        return Err(ToolDecodeError::InvalidParameter(format!(
            "expected numeric coordinate, got {v}"
        )));
    };
    let f = num
        .as_f64()
        .ok_or_else(|| ToolDecodeError::InvalidParameter(format!("unrepresentable number {v}")))?;
    let is_int = num.is_i64() || num.is_u64();
    Ok((f, is_int))
}

fn parse_target_from_obj(
    view: &ObservationRef,
    space: CoordinateSpace,
    obj: &Value,
) -> Result<Target, ToolDecodeError> {
    if let Some(target) = obj.get("target") {
        return extract_point_from_value(view, space, target);
    }
    if let (Some(xv), Some(yv)) = (obj.get("x"), obj.get("y")) {
        let (x, x_int) = json_num_and_int(xv)?;
        let (y, y_int) = json_num_and_int(yv)?;
        let pt = normalize_point(view, space, CoordinateUnit::Auto, x, y, x_int && y_int)?;
        return Ok(Target::Point(pt));
    }
    Err(ToolDecodeError::MissingField("target or x/y".to_string()))
}

fn parse_mouse_button(v: Option<&Value>) -> MouseButton {
    match v.and_then(Value::as_str).unwrap_or("left") {
        "right" => MouseButton::Right,
        "middle" => MouseButton::Middle,
        _ => MouseButton::Left,
    }
}

fn decode_single_action_obj(
    view: &ObservationRef,
    space: CoordinateSpace,
    obj: &Value,
) -> Result<Action, ToolDecodeError> {
    let kind = obj
        .get("kind")
        .or_else(|| obj.get("type"))
        .or_else(|| obj.get("action"))
        .and_then(Value::as_str)
        .ok_or_else(|| ToolDecodeError::MissingField("action.kind".to_string()))?;

    match kind {
        "move" => Ok(Action::Move {
            target: parse_target_from_obj(view, space, obj)?,
        }),
        "click" => Ok(Action::Click {
            target: parse_target_from_obj(view, space, obj)?,
            button: parse_mouse_button(obj.get("button")),
            count: obj
                .get("count")
                .and_then(Value::as_u64)
                .and_then(|n| u8::try_from(n).ok())
                .unwrap_or(1),
        }),
        "drag" => {
            let from = obj
                .get("from")
                .ok_or_else(|| ToolDecodeError::MissingField("from".to_string()))?;
            let to = obj
                .get("to")
                .ok_or_else(|| ToolDecodeError::MissingField("to".to_string()))?;
            Ok(Action::Drag {
                from: extract_point_from_value(view, space, from)?,
                to: extract_point_from_value(view, space, to)?,
            })
        }
        "scroll" => {
            let delta = obj
                .get("delta")
                .or_else(|| obj.get("dy"))
                .and_then(Value::as_i64)
                .and_then(|n| i32::try_from(n).ok())
                .ok_or_else(|| ToolDecodeError::MissingField("delta".to_string()))?;
            let target = if obj.get("target").is_some() || obj.get("x").is_some() {
                parse_target_from_obj(view, space, obj)?
            } else {
                Target::Point(NormalizedPoint { x: 0.5, y: 0.5 })
            };
            Ok(Action::Scroll { target, delta })
        }
        "text" | "type_text" => {
            let value = obj
                .get("value")
                .or_else(|| obj.get("text"))
                .and_then(Value::as_str)
                .ok_or_else(|| ToolDecodeError::MissingField("value".to_string()))?;
            Ok(Action::Text {
                value: value.to_string(),
            })
        }
        "key" | "press_key" => {
            let chord = if let Some(arr) = obj
                .get("chord")
                .or_else(|| obj.get("keys"))
                .and_then(Value::as_array)
            {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            } else if let Some(k) = obj.get("key").and_then(Value::as_str) {
                vec![k.to_string()]
            } else {
                return Err(ToolDecodeError::MissingField("chord/keys".to_string()));
            };
            Ok(Action::Key { chord })
        }
        "hold" => {
            let duration_ms = obj
                .get("duration_ms")
                .and_then(Value::as_u64)
                .ok_or_else(|| ToolDecodeError::MissingField("duration_ms".to_string()))?;
            let inputs = if let Some(keys) = obj.get("keys").and_then(Value::as_array) {
                HoldInputs::Keys {
                    keys: keys
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect(),
                    modifier: obj
                        .get("modifier")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                }
            } else {
                let target = parse_target_from_obj(view, space, obj)?;
                let Target::Point(anchor) = target else {
                    return Err(ToolDecodeError::InvalidParameter(
                        "hold button requires point anchor".to_string(),
                    ));
                };
                HoldInputs::Button {
                    button: parse_mouse_button(obj.get("button")),
                    anchor,
                }
            };
            Ok(Action::Hold {
                inputs,
                duration_ms,
            })
        }
        "release" => Ok(Action::Release),
        "release_all" => Ok(Action::ReleaseAll),
        "wait" => {
            let ms = obj
                .get("duration_ms")
                .or_else(|| obj.get("ms"))
                .and_then(Value::as_u64)
                .unwrap_or(250);
            Ok(Action::Wait {
                duration: Duration::from_millis(ms),
            })
        }
        "inspect" => {
            let target = if obj.get("target").is_some() || obj.get("x").is_some() {
                Some(parse_target_from_obj(view, space, obj)?)
            } else {
                None
            };
            Ok(Action::Inspect { target })
        }
        "annotate" | "circle" | "box" | "arrow" | "label" => {
            let shapes = decode_overlay_shapes(view, space, obj, kind)?;
            Ok(Action::Annotate { shapes })
        }
        other => Err(ToolDecodeError::InvalidParameter(format!(
            "unknown action kind `{other}`"
        ))),
    }
}

fn decode_overlay_shapes(
    view: &ObservationRef,
    space: CoordinateSpace,
    obj: &Value,
    kind: &str,
) -> Result<Vec<OverlayShape>, ToolDecodeError> {
    if kind == "annotate"
        && let Some(arr) = obj.get("shapes").and_then(Value::as_array)
    {
        let mut shapes = Vec::with_capacity(arr.len());
        for s in arr {
            let skind = s.get("kind").and_then(Value::as_str).unwrap_or("circle");
            shapes.extend(decode_overlay_shapes(view, space, s, skind)?);
        }
        return Ok(shapes);
    }
    match kind {
        "circle" => {
            let target = parse_target_from_obj(view, space, obj)?;
            let Target::Point(center) = target else {
                return Err(ToolDecodeError::InvalidParameter(
                    "circle requires point center".to_string(),
                ));
            };
            let radius_px = obj.get("radius_px").and_then(Value::as_f64).unwrap_or(24.0);
            Ok(vec![OverlayShape::Circle { center, radius_px }])
        }
        "label" => {
            let target = parse_target_from_obj(view, space, obj)?;
            let Target::Point(at) = target else {
                return Err(ToolDecodeError::InvalidParameter(
                    "label requires point `at`".to_string(),
                ));
            };
            let text = obj
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            Ok(vec![OverlayShape::Label { at, text }])
        }
        "arrow" => {
            let from_val = obj
                .get("from")
                .ok_or_else(|| ToolDecodeError::MissingField("from".to_string()))?;
            let to_val = obj
                .get("to")
                .ok_or_else(|| ToolDecodeError::MissingField("to".to_string()))?;
            let (Target::Point(from), Target::Point(to)) = (
                extract_point_from_value(view, space, from_val)?,
                extract_point_from_value(view, space, to_val)?,
            ) else {
                return Err(ToolDecodeError::InvalidParameter(
                    "arrow requires point from/to".to_string(),
                ));
            };
            Ok(vec![OverlayShape::Arrow { from, to }])
        }
        _ => {
            let x = obj.get("x").and_then(Value::as_i64).unwrap_or(0) as i32;
            let y = obj.get("y").and_then(Value::as_i64).unwrap_or(0) as i32;
            let width = obj.get("width").and_then(Value::as_u64).unwrap_or(100) as u32;
            let height = obj.get("height").and_then(Value::as_u64).unwrap_or(100) as u32;
            Ok(vec![OverlayShape::Box {
                bounds: PixelRect {
                    x,
                    y,
                    width,
                    height,
                },
            }])
        }
    }
}

fn decode_semantic_action(obj: &Value) -> Result<SemanticAction, ToolDecodeError> {
    let intent_str = obj
        .get("intent")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolDecodeError::MissingField("semantic_action.intent".to_string()))?;
    let intent = match intent_str {
        "open_url" => SemanticIntent::OpenUrl,
        "launch_app" => SemanticIntent::LaunchApp,
        "focus_window" => SemanticIntent::FocusWindow,
        "clipboard_paste" => SemanticIntent::ClipboardPaste,
        _ => {
            return Err(ToolDecodeError::InvalidParameter(format!(
                "unknown semantic intent `{intent_str}`"
            )));
        }
    };
    let target = obj
        .get("target")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolDecodeError::MissingField("semantic_action.target".to_string()))?
        .to_string();
    let expected_effect = obj
        .get("expected_effect")
        .and_then(Value::as_str)
        .unwrap_or("completed")
        .to_string();
    Ok(SemanticAction {
        intent,
        target,
        expected_effect,
    })
}

fn decode_json_tool_call(
    view: &ObservationRef,
    call_id: String,
    index: Option<usize>,
    raw_name: &str,
    args: &Value,
) -> Result<DecodedProposal, ToolDecodeError> {
    let post_action = match args.get("post_action").and_then(Value::as_str) {
        Some("client_managed") => PostActionMode::ClientManaged,
        _ => PostActionMode::Automatic,
    };
    let return_observation = args
        .get("return_observation")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if raw_name == "desktop_observe" {
        let roi = args.get("roi").and_then(|r| {
            Some(PixelRect {
                x: r.get("x")?.as_i64()? as i32,
                y: r.get("y")?.as_i64()? as i32,
                width: r.get("width")?.as_u64()? as u32,
                height: r.get("height")?.as_u64()? as u32,
            })
        });
        let max_size = args.get("max_size").and_then(|m| {
            let arr = m.as_array()?;
            if arr.len() == 2 {
                Some([arr[0].as_u64()? as u32, arr[1].as_u64()? as u32])
            } else {
                None
            }
        });
        let query = ObserveQuery {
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
        };
        return Ok(DecodedProposal {
            call_id,
            index,
            raw_name: raw_name.to_string(),
            payload: DecodedPayload::Observe(query),
            post_action,
            return_observation,
        });
    }

    let space = parse_coordinate_space(args)?;

    if let Some(action_obj) = args.get("action") {
        let action = decode_single_action_obj(view, space, action_obj)?;
        return Ok(DecodedProposal {
            call_id,
            index,
            raw_name: raw_name.to_string(),
            payload: DecodedPayload::Action(action),
            post_action,
            return_observation,
        });
    }

    if let Some(update_obj) = args.get("update") {
        if let Some(ready) = update_obj.get("ready") {
            let action = decode_single_action_obj(view, space, ready)?;
            return Ok(DecodedProposal {
                call_id,
                index,
                raw_name: raw_name.to_string(),
                payload: DecodedPayload::Action(action),
                post_action,
                return_observation,
            });
        }
        if let Some(sem) = update_obj.get("semantic_action") {
            let semantic = decode_semantic_action(sem)?;
            return Ok(DecodedProposal {
                call_id,
                index,
                raw_name: raw_name.to_string(),
                payload: DecodedPayload::Semantic(semantic),
                post_action,
                return_observation,
            });
        }
        if let Some(block) = update_obj.get("block") {
            let (steps_val, timing_val) = if block.is_array() {
                (block, None)
            } else {
                let s = block
                    .get("steps")
                    .ok_or_else(|| ToolDecodeError::MissingField("block.steps".to_string()))?;
                (s, block.get("timing"))
            };
            let steps_arr = steps_val.as_array().ok_or_else(|| {
                ToolDecodeError::InvalidParameter("block steps must be array".to_string())
            })?;
            let mut steps = Vec::with_capacity(steps_arr.len());
            for step_val in steps_arr {
                steps.push(decode_single_action_obj(view, space, step_val)?);
            }
            let timing = if let Some(t_arr) = timing_val.and_then(Value::as_array) {
                let mut list = Vec::with_capacity(t_arr.len());
                for t in t_arr {
                    list.push(StepTiming {
                        offset_ms: t.get("offset_ms").and_then(Value::as_u64).unwrap_or(0),
                        expiry_ms: t.get("expiry_ms").and_then(Value::as_u64).unwrap_or(1000),
                    });
                }
                Some(list)
            } else {
                None
            };
            return Ok(DecodedProposal {
                call_id,
                index,
                raw_name: raw_name.to_string(),
                payload: DecodedPayload::Sequence(ActionSequence {
                    steps,
                    timing,
                    checkpoints: Vec::new(),
                    foreground_pin: false,
                    deadline: Duration::from_secs(WORKFLOW_DEADLINE_SECS),
                }),
                post_action,
                return_observation,
            });
        }
    }

    if let Some(wf) = args.get("workflow") {
        let steps_arr = wf
            .get("steps")
            .and_then(Value::as_array)
            .ok_or_else(|| ToolDecodeError::MissingField("workflow.steps".to_string()))?;
        let mut steps = Vec::with_capacity(steps_arr.len());
        for s in steps_arr {
            steps.push(decode_single_action_obj(view, space, s)?);
        }
        let checkpoints = wf
            .get("checkpoints")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_u64().and_then(|n| u8::try_from(n).ok()))
                    .collect()
            })
            .unwrap_or_default();
        return Ok(DecodedProposal {
            call_id,
            index,
            raw_name: raw_name.to_string(),
            payload: DecodedPayload::Sequence(ActionSequence {
                steps,
                timing: None,
                checkpoints,
                foreground_pin: true,
                deadline: Duration::from_secs(WORKFLOW_DEADLINE_SECS),
            }),
            post_action,
            return_observation,
        });
    }

    // Fallback: direct action object or shorthand function name (`click`, `move`, `type_text`, ...)
    let mut synthesized = args.clone();
    if let Some(obj) = synthesized.as_object_mut()
        && !obj.contains_key("kind")
        && !obj.contains_key("type")
        && !raw_name.is_empty()
        && raw_name != "desktop_act"
    {
        obj.insert("kind".to_string(), Value::String(raw_name.to_string()));
    }
    let action = decode_single_action_obj(view, space, &synthesized)?;
    Ok(DecodedProposal {
        call_id,
        index,
        raw_name: raw_name.to_string(),
        payload: DecodedPayload::Action(action),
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

fn parse_xml_num(s: &str) -> Result<(f64, bool), ToolDecodeError> {
    let trimmed = s.trim();
    let is_int = !trimmed.contains('.');
    let val: f64 = trimmed
        .parse()
        .map_err(|_| ToolDecodeError::InvalidXml(format!("invalid number `{trimmed}`")))?;
    Ok((val, is_int))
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
            let (x, xi) = parse_xml_num(x_str)?;
            let (y, yi) = parse_xml_num(y_str)?;
            let pt = normalize_point(view, space, CoordinateUnit::Auto, x, y, xi && yi)?;
            if op == "move" {
                Action::Move {
                    target: Target::Point(pt),
                }
            } else {
                let button = match parse_xml_attr(inner, "button") {
                    Some("right") => MouseButton::Right,
                    Some("middle") => MouseButton::Middle,
                    _ => MouseButton::Left,
                };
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
        let (x, xi) = parse_xml_num(xs)?;
        let (y, yi) = parse_xml_num(ys)?;
        let pt = normalize_point(
            view,
            CoordinateSpace::SourceNormalized,
            CoordinateUnit::Auto,
            x,
            y,
            xi && yi,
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
