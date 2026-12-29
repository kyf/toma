//! Per-run preview channel. Only a successful terminal reply enters the agent loop.
use tokio::sync::mpsc::Sender;
use toma_core::{Error, Reply, Result};
use toma_model::{DeltaSink, ModelProvider, ModelRequest, ModelTurn, StreamEnd};

const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;

/// Ephemeral and unvalidated. Text is withheld for output contracts or custom policies.
/// Use RunReport.output for all business decisions. Sequence numbers start at zero per step.
#[derive(PartialEq, Eq)]
pub struct Preview {
    pub run_id: u64,
    pub step: u32,
    pub sequence: u64,
    pub bytes: usize,
    pub text: Option<String>,
}

pub(crate) async fn disconnected(tx: Option<&Sender<Preview>>) {
    match tx {
        Some(tx) => tx.closed().await,
        None => std::future::pending().await,
    }
}

struct Collector<'a> {
    tx: &'a Sender<Preview>,
    run_id: u64,
    step: u32,
    redact: bool,
    sequence: u64,
    text: String,
    failure: Option<Error>,
}

#[async_trait::async_trait]
impl DeltaSink for Collector<'_> {
    async fn push(&mut self, text: &str) -> Result<()> {
        if let Some(failure) = &self.failure {
            return Err(failure.clone());
        }
        if text.is_empty() {
            return Ok(());
        }
        if text.len() > MAX_TEXT_BYTES - self.text.len() {
            self.failure = Some(Error::StreamLimit);
            return Err(Error::StreamLimit);
        }
        let preview = Preview {
            run_id: self.run_id,
            step: self.step,
            sequence: self.sequence,
            bytes: text.len(),
            text: (!self.redact).then(|| text.to_owned()),
        };
        if self.tx.send(preview).await.is_err() {
            self.failure = Some(Error::Cancelled);
            return Err(Error::Cancelled);
        }
        self.text.push_str(text);
        self.sequence += 1;
        Ok(())
    }
}

pub(crate) async fn collect(
    model: &dyn ModelProvider,
    request: ModelRequest<'_>,
    state: &mut toma_model::ModelState,
    tx: &Sender<Preview>,
    run_id: u64,
    step: u32,
    redact: bool,
) -> Result<ModelTurn<Reply>> {
    let mut sink = Collector {
        tx,
        run_id,
        step,
        redact,
        sequence: 0,
        text: String::new(),
        failure: None,
    };
    let end = model.stream_in(request, &mut sink, state).await?;
    if let Some(failure) = sink.failure {
        return Err(failure);
    }
    match end {
        ModelTurn::Single(StreamEnd::Text) if !sink.text.trim().is_empty() => {
            Ok(ModelTurn::Single(Reply::Final(sink.text.into())))
        }
        ModelTurn::Single(StreamEnd::Tool(call)) if sink.text.is_empty() => {
            Ok(ModelTurn::Single(Reply::Call(call)))
        }
        ModelTurn::Batch(calls) if sink.text.is_empty() => Ok(ModelTurn::Batch(calls)),
        _ => Err(Error::Protocol),
    }
}
