/// The text a turn ended with, from the updates of its session: what the agent said after its last
/// tool call or plan, and of that only the last message where the agent tells messages apart. An
/// agent that gives its chunks no `messageId` may leave a retried reply's first part in it. Other
/// updates, such as a new session title, arrive between the chunks of one message.
#[derive(Default)]
pub struct Answer {
    message: Option<String>,
    pub text: String,
}

impl Answer {
    /// Returns whether the chunk begins another message.
    pub fn chunk(&mut self, message: Option<&str>, text: &str) -> bool {
        let begins = message.is_some() && self.message.as_deref() != message;
        if begins {
            self.message = message.map(str::to_owned);
            self.text.clear();
        }
        self.text.push_str(text);
        begins
    }

    pub fn tool(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::Answer;

    enum Update {
        Chunk(Option<&'static str>, &'static str),
        Tool,
        /// `session_info_update` or `usage_update`, which the host passes over.
        Other,
    }
    use Update::{Chunk, Other, Tool};

    fn answer(updates: &[Update]) -> String {
        let mut answer = Answer::default();
        for update in updates {
            match update {
                Chunk(message, text) => {
                    answer.chunk(*message, text);
                }
                Tool => answer.tool(),
                Other => {}
            }
        }
        answer.text
    }

    const NOTICE: Update = Chunk(None, "Warning: Model metadata not found.");

    /// Each sequence is one the agents sent when a scripted model ended a turn that way.
    #[test]
    fn the_answer_is_the_last_message_after_the_last_tool_call() {
        for (turn, updates, expected) in [
            (
                "text, tool, text, tool, answer; a title cuts the answer",
                &[
                    NOTICE,
                    Chunk(Some("m1"), "Let me look."),
                    Tool,
                    Tool,
                    Chunk(Some("m2"), "Once more."),
                    Tool,
                    Tool,
                    Chunk(Some("m3"), "FINAL paragra"),
                    Other,
                    Chunk(Some("m3"), "ph one.\n\nParagraph two."),
                ][..],
                "FINAL paragraph one.\n\nParagraph two.",
            ),
            (
                "the same without message IDs",
                &[
                    Chunk(None, "Let me look."),
                    Tool,
                    Chunk(None, "FINAL "),
                    Chunk(None, ""),
                    Chunk(None, "answer."),
                ],
                "FINAL answer.",
            ),
            (
                "text, tool, empty reply",
                &[Chunk(Some("m1"), "Let me look."), Tool, Tool],
                "",
            ),
            (
                "the same with an empty chunk",
                &[Chunk(None, "Let me look."), Tool, Chunk(None, "")],
                "",
            ),
            (
                "text, tool, a short reply",
                &[
                    Chunk(Some("m1"), "Let me look."),
                    Tool,
                    Chunk(Some("m2"), "ok"),
                ],
                "ok",
            ),
            (
                "two messages in one reply",
                &[Chunk(Some("m1"), "First."), Chunk(Some("m2"), "Second.")],
                "Second.",
            ),
            (
                "a reply cut off and sent again as another message",
                &[
                    Chunk(Some("m1"), "INDIA answer that is"),
                    Chunk(Some("m2"), "INDIA answer that is whole."),
                ],
                "INDIA answer that is whole.",
            ),
            (
                "the same without message IDs, which keeps the part sent first",
                &[
                    Chunk(None, "INDIA answer that is"),
                    Chunk(None, "Retrying (attempt 1/3)..."),
                    Other,
                    Chunk(None, "INDIA answer that is whole."),
                ],
                "INDIA answer that isRetrying (attempt 1/3)...INDIA answer that is whole.",
            ),
        ] {
            assert_eq!(answer(updates), expected, "{turn}");
        }
    }
}
