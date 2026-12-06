//! Export sanitized run lifecycle and execution metadata over OTLP.
use std::{
    env,
    error::Error,
    time::{Duration, SystemTime},
};

use burmalda_contracts::Run;
use chrono::DateTime;
use opentelemetry::{
    Context, KeyValue, global,
    trace::{Span, SpanId, SpanKind, Status, TraceContextExt, TraceId, Tracer},
};
use opentelemetry_otlp::{Protocol, WithExportConfig};
use opentelemetry_sdk::{
    Resource,
    trace::{IdGenerator, RandomIdGenerator, SdkTracerProvider},
};
use uuid::Uuid;

/// Enable trace export when an OTLP endpoint is supplied by the deployment.
pub fn install() -> Result<Option<SdkTracerProvider>, Box<dyn Error + Send + Sync>> {
    let configured = [
        "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
        "OTEL_EXPORTER_OTLP_ENDPOINT",
    ]
    .iter()
    .any(|key| env::var(key).is_ok_and(|value| !value.trim().is_empty()));
    if !configured {
        return Ok(None);
    }
    let exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_http()
        .with_protocol(Protocol::HttpBinary)
        .with_timeout(Duration::from_secs(4))
        .build()?;
    let service = env::var("OTEL_SERVICE_NAME").unwrap_or_else(|_| "burmalda-agent".into());
    let provider = SdkTracerProvider::builder()
        .with_resource(Resource::builder().with_service_name(service).build())
        .with_id_generator(RunIds(RandomIdGenerator::default()))
        .with_batch_exporter(exporter)
        .build();
    global::set_tracer_provider(provider.clone());
    Ok(Some(provider))
}

pub(crate) struct Scope {
    context: Context,
    finished: bool,
}

impl Scope {
    pub(crate) fn context(&self) -> Context {
        self.context.clone()
    }

    pub(crate) fn attribute(&self, attribute: KeyValue) {
        self.context.span().set_attribute(attribute);
    }

    pub(crate) fn finish(mut self, error: Option<&str>) {
        if let Some(code) = error {
            mark_error(&self.context, code);
        }
        self.context.span().end();
        self.finished = true;
    }

    pub(crate) fn traceparent(&self, run: Uuid) -> String {
        let span = self.context.span();
        let carrier = span.span_context();
        if carrier.is_valid() {
            let flags = carrier.trace_flags().to_u8();
            format!(
                "00-{}-{}-{flags:02x}",
                carrier.trace_id(),
                carrier.span_id()
            )
        } else {
            // Keep the gateway's existing correlation header when trace export is disabled.
            let span = Uuid::new_v4().simple().to_string();
            format!("00-{}-{}-01", run.simple(), &span[..16])
        }
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        if !self.finished {
            mark_error(&self.context, "interrupted");
            self.context.span().end();
        }
    }
}

pub(crate) fn start_run(run: &Run) -> Scope {
    let tracer = global::tracer("burmalda");
    let start = instant(&run.created_at).unwrap_or_else(SystemTime::now);
    let root = {
        let seed = Context::new().with_value(RunSeed(run.id));
        let _attached = seed.clone().attach();
        Context::new().with_span(
            tracer
                .span_builder("burmalda.run")
                .with_start_time(start)
                .with_attributes([
                    KeyValue::new("burmalda.run.id", run.id.to_string()),
                    KeyValue::new("burmalda.session.id", run.session_id.to_string()),
                    KeyValue::new("burmalda.channel", run.channel.as_str()),
                ])
                .start_with_context(&tracer, &seed),
        )
    };
    // Rebuild the queue interval from persisted times, including after a worker restart.
    let end = run
        .started_at
        .as_deref()
        .or(run.finished_at.as_deref())
        .and_then(instant)
        .unwrap_or_else(SystemTime::now)
        .max(start);
    let wait = end.duration_since(start).unwrap_or_default();
    let mut queue = tracer
        .span_builder("burmalda.run.queue")
        .with_start_time(start)
        .with_attributes([KeyValue::new(
            "burmalda.queue.wait_ms",
            wait.as_millis() as i64,
        )])
        .start_with_context(&tracer, &root);
    queue.end_with_timestamp(end);
    Scope {
        context: root,
        finished: false,
    }
}

pub(crate) fn model(run: Uuid, operation: &'static str, model: &str) -> Scope {
    scope(
        run,
        "burmalda.model.call",
        SpanKind::Client,
        vec![
            KeyValue::new("gen_ai.operation.name", operation),
            KeyValue::new("gen_ai.request.model", model.to_owned()),
        ],
    )
}

pub(crate) fn tool(run: Uuid, tool: &str) -> Scope {
    scope(
        run,
        "burmalda.tool.execute",
        SpanKind::Internal,
        vec![KeyValue::new("gen_ai.tool.name", tool.to_owned())],
    )
}

fn scope(run: Uuid, name: &'static str, kind: SpanKind, attributes: Vec<KeyValue>) -> Scope {
    let tracer = global::tracer("burmalda");
    let parent = Context::current();
    let builder = tracer
        .span_builder(name)
        .with_kind(kind)
        .with_attributes(attributes);
    let span = if parent.span().span_context().is_valid() {
        builder.start_with_context(&tracer, &parent)
    } else {
        let seed = parent.with_value(RunSeed(run));
        let _attached = seed.clone().attach();
        builder.start_with_context(&tracer, &seed)
    };
    Scope {
        context: parent.with_span(span),
        finished: false,
    }
}

fn mark_error(context: &Context, code: &str) {
    let span = context.span();
    span.set_attribute(KeyValue::new("error.type", code.to_owned()));
    span.set_status(Status::error(code.to_owned()));
}

struct RunSeed(Uuid);

#[derive(Debug)]
struct RunIds(RandomIdGenerator);

impl IdGenerator for RunIds {
    fn new_trace_id(&self) -> TraceId {
        Context::current().get::<RunSeed>().map_or_else(
            || self.0.new_trace_id(),
            |seed| TraceId::from_bytes(*seed.0.as_bytes()),
        )
    }

    fn new_span_id(&self) -> SpanId {
        self.0.new_span_id()
    }
}

fn instant(text: &str) -> Option<SystemTime> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(SystemTime::from)
}
