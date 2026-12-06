use std::{future::Future, sync::Arc};

use burmalda_contracts::{Problem, Run};

use crate::{
    agent::{Invocation, check, store_failure},
    gateway::LiteLlmGateway,
    store::Store,
};

const CHUNK_BYTES: usize = 1024;
const EMBEDDING_BATCH: usize = 8;

pub(crate) struct VectorMemory {
    gateway: Arc<LiteLlmGateway>,
    model: String,
}

impl VectorMemory {
    pub(crate) fn new(gateway: Arc<LiteLlmGateway>, model: String) -> Self {
        Self { gateway, model }
    }

    pub(crate) async fn recall<F, Check>(
        &self,
        store: &Store,
        run: &Run,
        invocation: Invocation,
        through: i64,
        check_cancel: &Check,
    ) -> Result<Vec<String>, Problem>
    where
        F: Future<Output = Result<bool, Problem>> + Send,
        Check: Fn() -> F + Sync,
    {
        if through == 0 {
            return Ok(vec![]);
        }
        check(check_cancel()).await?;
        if let Err(error) = self
            .index_next_turn(store, invocation, through, check_cancel)
            .await
        {
            if error.code == "cancelled" {
                return Err(error);
            }
            tracing::warn!(%invocation.run_id, code = %error.code, "memory indexing deferred");
        }
        if !store
            .has_memory(run.session_id, &self.model, through)
            .await
            .map_err(store_failure)?
        {
            return Ok(vec![]);
        }
        check(check_cancel()).await?;
        let query = chunks(&run.input).next().unwrap_or(&run.input);
        let mut query = self
            .gateway
            .embed(invocation, &self.model, &[query])
            .await?;
        store
            .search_memory(run.session_id, &self.model, through, query.remove(0))
            .await
            .map_err(store_failure)
    }

    async fn index_next_turn<F, Check>(
        &self,
        store: &Store,
        invocation: Invocation,
        through: i64,
        check_cancel: &Check,
    ) -> Result<(), Problem>
    where
        F: Future<Output = Result<bool, Problem>> + Send,
        Check: Fn() -> F + Sync,
    {
        let Some(turn) = store
            .next_memory_turn(invocation.session_id, &self.model, through)
            .await
            .map_err(store_failure)?
        else {
            return Ok(());
        };
        let text = format!("User: {}\nAssistant: {}", turn.input, turn.output);
        let parts: Vec<&str> = chunks(&text).collect();
        let mut embedded = Vec::with_capacity(parts.len());
        for batch in parts.chunks(EMBEDDING_BATCH) {
            check(check_cancel()).await?;
            let vectors = self.gateway.embed(invocation, &self.model, batch).await?;
            embedded.extend(batch.iter().map(|text| (*text).to_owned()).zip(vectors));
        }
        check(check_cancel()).await?;
        store
            .save_memory_turn(invocation.session_id, &self.model, turn.seq, embedded)
            .await
            .map_err(store_failure)
    }
}

fn chunks(mut text: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        let mut end = text.len().min(CHUNK_BYTES);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let part;
        (part, text) = text.split_at(end);
        Some(part)
    })
}
