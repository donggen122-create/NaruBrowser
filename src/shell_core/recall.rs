//! The shell snapshots the profile's memory stores and current consent for recall.
use super::{with_fields, Conversation, Core, MemorySource};
use crate::memory::recall_text_key as text_key;
use crate::semantic_recall::{Document, Source};
use std::collections::{HashMap, HashSet};

fn permits_recall(conversation: &Conversation) -> bool {
    conversation.is_v1()
        && conversation.is_ordinary()
        && !conversation.archived
        && !conversation.memory_off
}

fn source(conversation: &Conversation, row_id: u64, row_at: i64) -> Option<Source> {
    conversation.is_v1().then(|| Source {
        conversation_id: conversation.id.clone(),
        row_id,
        row_at,
    })
}

fn manual_source(
    origin: &MemorySource,
    conversations: &HashMap<&str, &Conversation>,
) -> Option<Source> {
    let MemorySource::Message {
        conversation_id,
        message_id,
    } = origin
    else {
        return None;
    };
    let (row, at) = message_id.strip_prefix("v1:")?.split_once(':')?;
    source(
        conversations.get(conversation_id.as_str())?,
        row.parse().ok()?,
        at.parse().ok()?,
    )
}

impl Core {
    pub(super) fn refresh_recall_consent(&self) {
        self.recall.set_allowed(
            self.workspace
                .conversations
                .iter()
                .filter(|conversation| permits_recall(conversation))
                .map(|conversation| conversation.id.clone())
                .collect(),
        );
    }

    pub(super) fn refresh_recall_documents(&self) {
        self.refresh_recall_consent();
        let conversations: HashMap<_, _> = self
            .workspace
            .conversations
            .iter()
            .map(|conversation| (conversation.id.as_str(), conversation))
            .collect();
        // A separately stored item takes precedence for automatic use even if
        // the user has since turned that item off.
        let manual_texts: HashSet<_> = self
            .memory
            .items()
            .iter()
            .map(|item| text_key(&item.text))
            .collect();
        let mut documents: Vec<_> = self
            .memory
            .items()
            .iter()
            .filter(|item| item.enabled)
            .map(|item| Document {
                kind: "memory",
                id: item.id.clone(),
                title: String::new(),
                text: item.text.clone(),
                source: manual_source(&item.source, &conversations),
                automatic: false,
            })
            .collect();

        let mut evidence = HashMap::new();
        let mut automatic_texts = HashSet::new();
        for (id, text, conversation_id, row, at) in self.episodes.recall_facts() {
            if text.chars().count() > crate::memory::MAX_TEXT_CHARS
                || crate::memory::detect_secret(text).is_some()
            {
                continue;
            }
            let conversation = conversations.get(conversation_id).copied();
            let can_use =
                conversation.is_some_and(permits_recall) && !manual_texts.contains(&text_key(text));
            let origin = conversation.and_then(|conversation| source(conversation, row, at));
            evidence.insert(id, (origin.clone(), can_use));
            documents.push(Document {
                kind: "episode",
                id: id.to_owned(),
                title: String::new(),
                text: text.to_owned(),
                source: origin,
                automatic: can_use && automatic_texts.insert(text_key(text)),
            });
        }

        for (title, text, source_ids) in self.dreams.recall_topics() {
            // A summary may contain details from any supporting fact. Stop
            // using it when a supporting fact expires or is deleted.
            if source_ids.is_empty()
                || source_ids
                    .iter()
                    .any(|id| !evidence.contains_key(id.as_str()))
            {
                continue;
            }
            let origins = source_ids.iter().filter_map(|id| evidence.get(id.as_str()));
            let origin = origins.clone().find_map(|(origin, _)| origin.clone());
            let can_use = !manual_texts.contains(&text_key(text))
                && origins.into_iter().all(|(_, can_use)| *can_use);
            documents.push(Document {
                kind: "topic",
                id: title.to_owned(),
                title: title.to_owned(),
                text: text.to_owned(),
                source: origin,
                automatic: can_use && automatic_texts.insert(text_key(text)),
            });
        }
        self.recall.update(documents, self.memory.enabled());
    }

    pub(super) fn search_recall(&mut self, query: &str) -> Result<(), String> {
        let fields = self.recall.search(query.trim())?;
        self.reply = self.reply.take().map(|reply| with_fields(reply, fields));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_v1_conversation(id: &str) -> Conversation {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "title": "Title",
            "provider": "openai-codex",
            "model": "model",
            "messages": [],
            "archived": false,
            "created_at": 1000,
            "updated_at": 1000,
            "runtime": "v1"
        }))
        .unwrap()
    }

    #[test]
    fn manual_source_parses_v1_citation_metadata() {
        let conversation = test_v1_conversation("conv-101");
        let mut convs = HashMap::new();
        convs.insert("conv-101", &conversation);

        let mem_src = MemorySource::Message {
            conversation_id: "conv-101".to_string(),
            message_id: "v1:42:1700000000".to_string(),
        };

        let parsed = manual_source(&mem_src, &convs);
        assert!(parsed.is_some());
        let src = parsed.unwrap();
        assert_eq!(src.conversation_id, "conv-101");
        assert_eq!(src.row_id, 42);
        assert_eq!(src.row_at, 1700000000);
    }

    #[test]
    fn manual_source_rejects_malformed_or_unknown() {
        let mut convs = HashMap::new();
        let mem_src_unknown = MemorySource::Message {
            conversation_id: "unknown".to_string(),
            message_id: "v1:1:1".to_string(),
        };
        assert!(manual_source(&mem_src_unknown, &convs).is_none());

        let conversation = test_v1_conversation("conv-101");
        convs.insert("conv-101", &conversation);
        let mem_src_bad_fmt = MemorySource::Message {
            conversation_id: "conv-101".to_string(),
            message_id: "bad:1:1".to_string(),
        };
        assert!(manual_source(&mem_src_bad_fmt, &convs).is_none());
    }
}
