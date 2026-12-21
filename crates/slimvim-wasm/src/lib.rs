#![deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use wasm_bindgen::prelude::*;

#[cfg(feature = "syntax")]
use slimvim_syntax::{InputEdit, ParseReport, Point, SyntaxLanguage, SyntaxSession, sample_source};

#[wasm_bindgen]
pub fn spike_ping() -> u32 {
    42
}

#[cfg(feature = "syntax")]
#[wasm_bindgen]
pub struct WasmParseReport {
    completed: bool,
    canceled: bool,
    progress_callbacks: usize,
    has_tree: bool,
    root_has_error: bool,
    node_count: usize,
}

#[cfg(feature = "syntax")]
#[wasm_bindgen]
impl WasmParseReport {
    #[wasm_bindgen(getter)]
    pub fn completed(&self) -> bool {
        self.completed
    }

    #[wasm_bindgen(getter)]
    pub fn canceled(&self) -> bool {
        self.canceled
    }

    #[wasm_bindgen(getter)]
    pub fn progress_callbacks(&self) -> usize {
        self.progress_callbacks
    }

    #[wasm_bindgen(getter)]
    pub fn has_tree(&self) -> bool {
        self.has_tree
    }

    #[wasm_bindgen(getter)]
    pub fn root_has_error(&self) -> bool {
        self.root_has_error
    }

    #[wasm_bindgen(getter)]
    pub fn node_count(&self) -> usize {
        self.node_count
    }
}

#[cfg(feature = "syntax")]
impl From<ParseReport> for WasmParseReport {
    fn from(value: ParseReport) -> Self {
        Self {
            completed: value.completed,
            canceled: value.canceled,
            progress_callbacks: value.progress_callbacks,
            has_tree: value.has_tree,
            root_has_error: value.root_has_error,
            node_count: value.node_count,
        }
    }
}

#[cfg(feature = "syntax")]
#[wasm_bindgen]
pub struct WasmSyntaxSession {
    inner: SyntaxSession,
}

#[cfg(feature = "syntax")]
#[wasm_bindgen]
impl WasmSyntaxSession {
    #[wasm_bindgen(constructor)]
    pub fn new(language_id: &str) -> Result<Self, JsValue> {
        let language = SyntaxLanguage::from_id(language_id)
            .ok_or_else(|| JsValue::from_str(&format!("unknown language id: {language_id}")))?;
        let inner = SyntaxSession::new(language)
            .map_err(|err| JsValue::from_str(&err.to_string()))?;
        Ok(Self { inner })
    }

    #[wasm_bindgen(js_name = parse)]
    pub fn parse(
        &mut self,
        source: &str,
        max_progress_steps: Option<u32>,
    ) -> Result<WasmParseReport, JsValue> {
        let report = self
            .inner
            .parse(source, max_progress_steps.map(|v| v as usize))
            .map_err(|err| JsValue::from_str(&err.to_string()))?;
        Ok(report.into())
    }

    #[wasm_bindgen(js_name = editAndReparse)]
    #[allow(clippy::too_many_arguments)]
    pub fn edit_and_reparse(
        &mut self,
        start_byte: u32,
        old_end_byte: u32,
        new_end_byte: u32,
        start_row: u32,
        start_col: u32,
        old_end_row: u32,
        old_end_col: u32,
        new_end_row: u32,
        new_end_col: u32,
        new_source: &str,
        max_progress_steps: Option<u32>,
    ) -> Result<WasmParseReport, JsValue> {
        let edit = InputEdit {
            start_byte: start_byte as usize,
            old_end_byte: old_end_byte as usize,
            new_end_byte: new_end_byte as usize,
            start_position: Point::new(start_row as usize, start_col as usize),
            old_end_position: Point::new(old_end_row as usize, old_end_col as usize),
            new_end_position: Point::new(new_end_row as usize, new_end_col as usize),
        };
        let report = self
            .inner
            .edit_and_reparse(&edit, new_source, max_progress_steps.map(|v| v as usize))
            .map_err(|err| JsValue::from_str(&err.to_string()))?;
        Ok(report.into())
    }

    #[wasm_bindgen(js_name = highlightCount)]
    pub fn highlight_count(
        &self,
        source: &str,
        start_byte: u32,
        end_byte: u32,
    ) -> Result<usize, JsValue> {
        let spans = self
            .inner
            .highlight_range(source, start_byte as usize, end_byte as usize)
            .map_err(|err| JsValue::from_str(&err.to_string()))?;
        Ok(spans.len())
    }

    #[wasm_bindgen(js_name = treeStartByte)]
    pub fn tree_start_byte(&self) -> Option<u32> {
        self.inner
            .tree()
            .and_then(|tree| u32::try_from(tree.root_node().start_byte()).ok())
    }
}

#[cfg(feature = "syntax")]
#[wasm_bindgen(js_name = supportedLanguageIds)]
pub fn supported_language_ids() -> Vec<String> {
    SyntaxLanguage::ALL
        .iter()
        .map(|lang| lang.id().to_owned())
        .collect()
}

#[cfg(feature = "syntax")]
#[wasm_bindgen(js_name = sampleSourceForLanguage)]
pub fn sample_source_for_language(language_id: &str) -> Result<String, JsValue> {
    let language = SyntaxLanguage::from_id(language_id)
        .ok_or_else(|| JsValue::from_str(&format!("unknown language id: {language_id}")))?;
    Ok(sample_source(language).to_owned())
}
