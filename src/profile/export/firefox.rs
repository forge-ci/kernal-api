//! Firefox Profiler JSON export (S15 / #644).
//!
//! Emits the "processed profile" shape the Firefox Profiler UI ingests
//! directly, so an operator can drag an export onto profiler.firefox.com and
//! get its call tree, stack chart, and inverted view for free.
//!
//! The format is column-oriented: a thread carries parallel arrays
//! (`stackTable`, `frameTable`, `funcTable`) that reference each other by
//! index, with every string in one `stringArray`. That is what makes it
//! compact for large profiles, and it is why the encoder below is written as a
//! set of interning tables rather than as nested objects.

use std::collections::HashMap;

use serde::ser::SerializeStruct;
use serde::{Serialize, Serializer};
use serde_json::Value;

use crate::profile::SessionResult;

/// Interning tables for one thread.
#[derive(Debug, Default)]
struct Tables {
    strings: Vec<String>,
    string_index: HashMap<String, usize>,

    func_names: Vec<usize>,
    func_index: HashMap<usize, usize>,

    frame_funcs: Vec<usize>,
    frame_index: HashMap<usize, usize>,

    /// `stackTable` rows: `(prefix, frame)`. A stack is a linked list through
    /// `prefix`, which is what lets two stacks that share a root share its
    /// rows instead of repeating them.
    stack_prefix: Vec<Option<usize>>,
    stack_frame: Vec<usize>,
    stack_index: HashMap<(Option<usize>, usize), usize>,
}

impl Tables {
    fn string(&mut self, value: &str) -> usize {
        if let Some(existing) = self.string_index.get(value) {
            return *existing;
        }
        let position = self.strings.len();
        self.strings.push(value.to_string());
        self.string_index.insert(value.to_string(), position);
        position
    }

    fn func(&mut self, name: &str) -> usize {
        let name_index = self.string(name);
        if let Some(existing) = self.func_index.get(&name_index) {
            return *existing;
        }
        let position = self.func_names.len();
        self.func_names.push(name_index);
        self.func_index.insert(name_index, position);
        position
    }

    fn frame(&mut self, name: &str) -> usize {
        let func = self.func(name);
        if let Some(existing) = self.frame_index.get(&func) {
            return *existing;
        }
        let position = self.frame_funcs.len();
        self.frame_funcs.push(func);
        self.frame_index.insert(func, position);
        position
    }

    fn stack(&mut self, prefix: Option<usize>, frame: usize) -> usize {
        if let Some(existing) = self.stack_index.get(&(prefix, frame)) {
            return *existing;
        }
        let position = self.stack_prefix.len();
        self.stack_prefix.push(prefix);
        self.stack_frame.push(frame);
        self.stack_index.insert((prefix, frame), position);
        position
    }
}

struct FirefoxProfile {
    meta: FirefoxMeta,
    libs: Vec<()>,
    threads: Vec<FirefoxThread>,
}

impl Serialize for FirefoxProfile {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("FirefoxProfile", 3)?;
        s.serialize_field("meta", &self.meta)?;
        s.serialize_field("libs", &self.libs)?;
        s.serialize_field("threads", &self.threads)?;
        s.end()
    }
}

struct FirefoxMeta {
    version: u32,
    preprocessed_profile_version: u32,
    interval: f64,
    start_time: f64,
    process_type: u32,
    product: &'static str,
    stackwalk: u32,
    sample_units: FirefoxSampleUnits,
    categories: Vec<FirefoxCategory>,
    marker_schema: Vec<()>,
}

impl Serialize for FirefoxMeta {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("FirefoxMeta", 10)?;
        s.serialize_field("version", &self.version)?;
        s.serialize_field(
            "preprocessedProfileVersion",
            &self.preprocessed_profile_version,
        )?;
        s.serialize_field("interval", &self.interval)?;
        s.serialize_field("startTime", &self.start_time)?;
        s.serialize_field("processType", &self.process_type)?;
        s.serialize_field("product", &self.product)?;
        s.serialize_field("stackwalk", &self.stackwalk)?;
        s.serialize_field("sampleUnits", &self.sample_units)?;
        s.serialize_field("categories", &self.categories)?;
        s.serialize_field("markerSchema", &self.marker_schema)?;
        s.end()
    }
}

struct FirefoxSampleUnits {
    time: &'static str,
    event_delay: &'static str,
    thread_cpu_delta: &'static str,
}

impl Serialize for FirefoxSampleUnits {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("FirefoxSampleUnits", 3)?;
        s.serialize_field("time", &self.time)?;
        s.serialize_field("eventDelay", &self.event_delay)?;
        s.serialize_field("threadCPUDelta", &self.thread_cpu_delta)?;
        s.end()
    }
}

struct FirefoxCategory {
    name: &'static str,
    color: &'static str,
    subcategories: Vec<&'static str>,
}

impl Serialize for FirefoxCategory {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("FirefoxCategory", 3)?;
        s.serialize_field("name", &self.name)?;
        s.serialize_field("color", &self.color)?;
        s.serialize_field("subcategories", &self.subcategories)?;
        s.end()
    }
}

struct FirefoxThread {
    name: &'static str,
    is_main_thread: bool,
    process_type: &'static str,
    process_name: &'static str,
    pid: &'static str,
    tid: u32,
    register_time: u64,
    unregister_time: Option<u64>,
    process_startup_time: u64,
    process_shutdown_time: Option<u64>,
    samples: FirefoxSamples,
    markers: FirefoxMarkers,
    stack_table: FirefoxStackTable,
    frame_table: FirefoxFrameTable,
    func_table: FirefoxFuncTable,
    resource_table: FirefoxResourceTable,
    native_symbols: FirefoxNativeSymbols,
    string_array: Vec<String>,
}

impl Serialize for FirefoxThread {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("FirefoxThread", 18)?;
        s.serialize_field("name", &self.name)?;
        s.serialize_field("isMainThread", &self.is_main_thread)?;
        s.serialize_field("processType", &self.process_type)?;
        s.serialize_field("processName", &self.process_name)?;
        s.serialize_field("pid", &self.pid)?;
        s.serialize_field("tid", &self.tid)?;
        s.serialize_field("registerTime", &self.register_time)?;
        s.serialize_field("unregisterTime", &self.unregister_time)?;
        s.serialize_field("processStartupTime", &self.process_startup_time)?;
        s.serialize_field("processShutdownTime", &self.process_shutdown_time)?;
        s.serialize_field("samples", &self.samples)?;
        s.serialize_field("markers", &self.markers)?;
        s.serialize_field("stackTable", &self.stack_table)?;
        s.serialize_field("frameTable", &self.frame_table)?;
        s.serialize_field("funcTable", &self.func_table)?;
        s.serialize_field("resourceTable", &self.resource_table)?;
        s.serialize_field("nativeSymbols", &self.native_symbols)?;
        s.serialize_field("stringArray", &self.string_array)?;
        s.end()
    }
}

struct FirefoxSamples {
    stack: Vec<usize>,
    time: Vec<f64>,
    weight: Vec<u64>,
    weight_type: &'static str,
    length: usize,
}

impl Serialize for FirefoxSamples {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("FirefoxSamples", 5)?;
        s.serialize_field("stack", &self.stack)?;
        s.serialize_field("time", &self.time)?;
        s.serialize_field("weight", &self.weight)?;
        s.serialize_field("weightType", &self.weight_type)?;
        s.serialize_field("length", &self.length)?;
        s.end()
    }
}

struct FirefoxMarkers {
    data: Vec<()>,
    name: Vec<()>,
    start_time: Vec<()>,
    end_time: Vec<()>,
    phase: Vec<()>,
    category: Vec<()>,
    length: usize,
}

impl Serialize for FirefoxMarkers {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("FirefoxMarkers", 7)?;
        s.serialize_field("data", &self.data)?;
        s.serialize_field("name", &self.name)?;
        s.serialize_field("startTime", &self.start_time)?;
        s.serialize_field("endTime", &self.end_time)?;
        s.serialize_field("phase", &self.phase)?;
        s.serialize_field("category", &self.category)?;
        s.serialize_field("length", &self.length)?;
        s.end()
    }
}

struct FirefoxStackTable {
    prefix: Vec<Option<usize>>,
    frame: Vec<usize>,
    category: Vec<usize>,
    subcategory: Vec<usize>,
    length: usize,
}

impl Serialize for FirefoxStackTable {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("FirefoxStackTable", 5)?;
        s.serialize_field("prefix", &self.prefix)?;
        s.serialize_field("frame", &self.frame)?;
        s.serialize_field("category", &self.category)?;
        s.serialize_field("subcategory", &self.subcategory)?;
        s.serialize_field("length", &self.length)?;
        s.end()
    }
}

struct FirefoxFrameTable {
    func: Vec<usize>,
    category: Vec<Option<usize>>,
    subcategory: Vec<Option<usize>>,
    address: Vec<i64>,
    line: Vec<Option<u32>>,
    column: Vec<Option<u32>>,
    inner_window_id: Vec<Option<u64>>,
    implementation: Vec<Option<usize>>,
    inline_depth: Vec<usize>,
    native_symbol: Vec<Option<usize>>,
    length: usize,
}

impl Serialize for FirefoxFrameTable {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("FirefoxFrameTable", 11)?;
        s.serialize_field("func", &self.func)?;
        s.serialize_field("category", &self.category)?;
        s.serialize_field("subcategory", &self.subcategory)?;
        s.serialize_field("address", &self.address)?;
        s.serialize_field("line", &self.line)?;
        s.serialize_field("column", &self.column)?;
        s.serialize_field("innerWindowID", &self.inner_window_id)?;
        s.serialize_field("implementation", &self.implementation)?;
        s.serialize_field("inlineDepth", &self.inline_depth)?;
        s.serialize_field("nativeSymbol", &self.native_symbol)?;
        s.serialize_field("length", &self.length)?;
        s.end()
    }
}

struct FirefoxFuncTable {
    name: Vec<usize>,
    is_js: Vec<bool>,
    relevant_for_js: Vec<bool>,
    resource: Vec<i64>,
    file_name: Vec<Option<usize>>,
    line_number: Vec<Option<u32>>,
    column_number: Vec<Option<u32>>,
    length: usize,
}

impl Serialize for FirefoxFuncTable {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("FirefoxFuncTable", 8)?;
        s.serialize_field("name", &self.name)?;
        s.serialize_field("isJS", &self.is_js)?;
        s.serialize_field("relevantForJS", &self.relevant_for_js)?;
        s.serialize_field("resource", &self.resource)?;
        s.serialize_field("fileName", &self.file_name)?;
        s.serialize_field("lineNumber", &self.line_number)?;
        s.serialize_field("columnNumber", &self.column_number)?;
        s.serialize_field("length", &self.length)?;
        s.end()
    }
}

struct FirefoxResourceTable {
    lib: Vec<()>,
    name: Vec<()>,
    host: Vec<()>,
    kind: Vec<()>,
    length: usize,
}

impl Serialize for FirefoxResourceTable {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("FirefoxResourceTable", 5)?;
        s.serialize_field("lib", &self.lib)?;
        s.serialize_field("name", &self.name)?;
        s.serialize_field("host", &self.host)?;
        s.serialize_field("type", &self.kind)?;
        s.serialize_field("length", &self.length)?;
        s.end()
    }
}

struct FirefoxNativeSymbols {
    lib_index: Vec<()>,
    address: Vec<()>,
    name: Vec<()>,
    function_size: Vec<()>,
    length: usize,
}

impl Serialize for FirefoxNativeSymbols {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("FirefoxNativeSymbols", 5)?;
        s.serialize_field("libIndex", &self.lib_index)?;
        s.serialize_field("address", &self.address)?;
        s.serialize_field("name", &self.name)?;
        s.serialize_field("functionSize", &self.function_size)?;
        s.serialize_field("length", &self.length)?;
        s.end()
    }
}

fn build_firefox_thread(result: &SessionResult, interval_ms: f64) -> FirefoxThread {
    let mut tables = Tables::default();
    let mut sample_stacks: Vec<usize> = Vec::new();
    let mut sample_times: Vec<f64> = Vec::new();
    let mut sample_weights: Vec<u64> = Vec::new();
    let mut clock_ms = 0.0f64;

    for (stack, count) in result.folded() {
        // Root-first, building the prefix chain as we descend.
        let mut prefix: Option<usize> = None;
        for frame_name in &stack {
            let frame = tables.frame(frame_name);
            prefix = Some(tables.stack(prefix, frame));
        }
        let Some(leaf) = prefix else {
            continue;
        };
        // One row per folded stack, weighted by its count. Emitting `count`
        // identical rows instead would be equivalent but would inflate a long
        // profile by orders of magnitude, and `weight` exists precisely so it
        // does not have to.
        sample_stacks.push(leaf);
        sample_times.push(clock_ms);
        sample_weights.push(count);
        clock_ms += interval_ms * count as f64;
    }

    let sample_len = sample_weights.len();
    let stack_len = tables.stack_prefix.len();
    let frame_len = tables.frame_funcs.len();
    let func_len = tables.func_names.len();

    FirefoxThread {
        name: "All threads",
        is_main_thread: true,
        process_type: "default",
        process_name: "profiled",
        pid: "0",
        tid: 0,
        register_time: 0,
        unregister_time: None,
        process_startup_time: 0,
        process_shutdown_time: None,
        samples: FirefoxSamples {
            stack: sample_stacks,
            time: sample_times,
            weight: sample_weights,
            weight_type: "samples",
            length: sample_len,
        },
        markers: FirefoxMarkers {
            data: Vec::new(),
            name: Vec::new(),
            start_time: Vec::new(),
            end_time: Vec::new(),
            phase: Vec::new(),
            category: Vec::new(),
            length: 0,
        },
        stack_table: FirefoxStackTable {
            prefix: tables.stack_prefix,
            frame: tables.stack_frame,
            category: vec![0usize; stack_len],
            subcategory: vec![0usize; stack_len],
            length: stack_len,
        },
        frame_table: FirefoxFrameTable {
            func: tables.frame_funcs,
            category: vec![None; frame_len],
            subcategory: vec![None; frame_len],
            address: vec![-1i64; frame_len],
            line: vec![None; frame_len],
            column: vec![None; frame_len],
            inner_window_id: vec![None; frame_len],
            implementation: vec![None; frame_len],
            inline_depth: vec![0usize; frame_len],
            native_symbol: vec![None; frame_len],
            length: frame_len,
        },
        func_table: FirefoxFuncTable {
            name: tables.func_names,
            is_js: vec![false; func_len],
            relevant_for_js: vec![false; func_len],
            resource: vec![-1i64; func_len],
            file_name: vec![None; func_len],
            line_number: vec![None; func_len],
            column_number: vec![None; func_len],
            length: func_len,
        },
        resource_table: FirefoxResourceTable {
            lib: Vec::new(),
            name: Vec::new(),
            host: Vec::new(),
            kind: Vec::new(),
            length: 0,
        },
        native_symbols: FirefoxNativeSymbols {
            lib_index: Vec::new(),
            address: Vec::new(),
            name: Vec::new(),
            function_size: Vec::new(),
            length: 0,
        },
        string_array: tables.strings,
    }
}

fn build_firefox_meta(result: &SessionResult, interval_ms: f64) -> FirefoxMeta {
    FirefoxMeta {
        version: 27,
        preprocessed_profile_version: 48,
        interval: interval_ms,
        start_time: result.start_unix_nanos as f64 / 1_000_000.0,
        process_type: 0,
        product: "rpprobed",
        stackwalk: 1,
        sample_units: FirefoxSampleUnits {
            time: "ms",
            event_delay: "ms",
            thread_cpu_delta: "ns",
        },
        categories: vec![
            FirefoxCategory {
                name: "Other",
                color: "grey",
                subcategories: vec!["Other"],
            },
            FirefoxCategory {
                name: "Native",
                color: "blue",
                subcategories: vec!["Other"],
            },
        ],
        marker_schema: Vec::new(),
    }
}

fn build_firefox_profile(result: &SessionResult) -> FirefoxProfile {
    let interval_ms = result.period_nanos as f64 / 1_000_000.0;
    let thread = build_firefox_thread(result, interval_ms);
    FirefoxProfile {
        meta: build_firefox_meta(result, interval_ms),
        libs: Vec::new(),
        threads: vec![thread],
    }
}

/// Render a session as Firefox Profiler JSON.
pub fn to_firefox_json(result: &SessionResult) -> String {
    serde_json::to_string(&build_firefox_profile(result))
        .expect("FirefoxProfile serialization is infallible")
}

/// Render a session as a `serde_json::Value`, so a test can assert on it
/// without reparsing.
pub fn to_firefox_value(result: &SessionResult) -> Value {
    serde_json::to_value(build_firefox_profile(result))
        .expect("FirefoxProfile Value conversion is infallible")
}
