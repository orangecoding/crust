//! What somebody has said to Home Assistant in one tab. What it looks like is in `homeline`.

use crate::home::{Asking, Event, Failure};

/// So many sentences with their answers stay.
const MOST: usize = 50;

/// What a key or a click does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Send,
    /// Forgets the conversation and begins a new one.
    New,
    Close,
    Cancel,
    ShowSettings,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Turn {
    pub sentence: String,
    /// Or the reason why there is none.
    pub answer: String,
    pub has_failed: bool,
}

#[derive(Default)]
pub struct HomeChat {
    pub is_open: bool,
    /// The user was typing here, and not in the terminal, when the tab was left.
    pub has_keyboard: bool,
    /// What is in the field.
    pub draft: String,
    pub turns: Vec<Turn>,
    /// The sentence on its way.
    pub waiting: Option<String>,
    /// What is there of its answer.
    pub partial: String,
    /// Goes on with the next sentence.
    pub conversation: Option<String>,
    /// Of the sentence on its way. Answers to an earlier one do not count.
    pub number: u64,
    pub asking: Option<Asking>,
    /// The last failure was about the token.
    is_refused: bool,
    /// What was sent, for the arrow keys.
    sent: Vec<String>,
    /// How many steps back the field is in that, and what was in it before.
    back: usize,
    aside: String,
}

impl HomeChat {
    /// Takes the sentence out of the field. `None` if there is nothing to send, or not now.
    pub fn submit(&mut self, number: u64) -> Option<String> {
        let sentence = self.draft.trim().to_string();
        if sentence.is_empty() || self.waiting.is_some() {
            return None;
        }
        self.draft.clear();
        self.back = 0;
        if self.sent.last() != Some(&sentence) {
            push(&mut self.sent, sentence.clone());
        }
        self.number = number;
        self.waiting = Some(sentence.clone());
        Some(sentence)
    }

    /// Takes in news about a sentence. Returns whether there is something new to see.
    pub fn hear(&mut self, number: u64, event: Event) -> bool {
        if self.number != number || self.waiting.is_none() {
            return false;
        }
        let (answer, failure) = match event {
            Event::Began(conversation) => {
                self.conversation = Some(conversation);
                return false;
            }
            Event::Text(text) => {
                self.partial = text;
                return true;
            }
            Event::Done(answer) => (answer, None),
            Event::Failed(failure) => (failure.explain(), Some(failure)),
        };
        let sentence = self.waiting.take().unwrap_or_default();
        self.partial.clear();
        self.asking = None;
        self.is_refused = matches!(failure, Some(Failure::Refused | Failure::Keychain));
        if let Some(Failure::GaveUp(_)) = failure {
            self.conversation = None;
        }
        if failure.is_some() {
            self.draft = sentence.clone();
        }
        let turn = Turn {
            sentence,
            answer,
            has_failed: failure.is_some(),
        };
        push(&mut self.turns, turn);
        true
    }

    /// Stops waiting. The sentence goes back into the field.
    pub fn call_off(&mut self) {
        self.asking = None;
        self.partial.clear();
        if let Some(sentence) = self.waiting.take() {
            self.draft = sentence;
        }
    }

    /// Puts the sentence before this one into the field.
    pub fn older(&mut self) {
        if self.back == 0 {
            self.aside = self.draft.clone();
        }
        self.walk((self.back + 1).min(self.sent.len()));
    }

    /// The other way, back to what the user was writing.
    pub fn newer(&mut self) {
        self.walk(self.back.saturating_sub(1));
    }

    fn walk(&mut self, back: usize) {
        if back == self.back {
            return;
        }
        self.back = back;
        self.draft = match back {
            0 => std::mem::take(&mut self.aside),
            _ => self.sent[self.sent.len() - back].clone(),
        };
    }

    /// Begins a new conversation. What is in the field stays, and so do the arrow keys.
    pub fn renew(&mut self) {
        self.turns.clear();
        self.conversation = None;
        self.is_refused = false;
    }

    /// The settings are the place to go on.
    pub fn is_refused(&self) -> bool {
        self.is_refused
    }

    /// The keys that do something now, and what they do.
    pub fn hints(&self) -> Vec<(&'static str, &'static str, Act)> {
        if self.waiting.is_some() {
            return vec![("esc", "stop waiting", Act::Cancel)];
        }
        let mut hints = vec![("⏎", "send", Act::Send)];
        if !self.turns.is_empty() {
            hints.push(("⌘N", "new", Act::New));
        }
        if self.is_refused {
            hints.push(("⌘,", "settings", Act::ShowSettings));
        }
        hints.push(("esc", "close", Act::Close));
        hints
    }
}

/// Lets go of the oldest one if there are too many.
fn push<T>(all: &mut Vec<T>, one: T) {
    if all.len() == MOST {
        all.remove(0);
    }
    all.push(one);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(chat: &mut HomeChat, number: u64, sentence: &str, answer: &str) {
        chat.draft = sentence.into();
        assert!(chat.submit(number).is_some());
        assert!(chat.hear(number, Event::Done(answer.into())));
    }

    fn keys(chat: &HomeChat) -> Vec<(&'static str, &'static str)> {
        chat.hints().iter().map(|h| (h.0, h.1)).collect()
    }

    #[test]
    fn a_sentence_and_its_answer() {
        let mut chat = HomeChat {
            draft: "  Licht an ".into(),
            ..HomeChat::default()
        };
        assert_eq!(chat.submit(1).as_deref(), Some("Licht an"));
        assert_eq!(chat.draft, "");
        assert_eq!(chat.waiting.as_deref(), Some("Licht an"));
        chat.hear(1, Event::Began("conv-1".into()));
        assert!(chat.hear(1, Event::Text("Das ".into())));
        assert_eq!(chat.partial, "Das ");
        assert!(chat.hear(1, Event::Done("Das Licht ist an.".into())));
        let turn = Turn {
            sentence: "Licht an".into(),
            answer: "Das Licht ist an.".into(),
            has_failed: false,
        };
        assert_eq!(chat.turns, [turn]);
        assert_eq!((chat.waiting, chat.partial.as_str()), (None, ""));
        assert_eq!(chat.conversation.as_deref(), Some("conv-1"));
    }

    #[test]
    fn nothing_to_send() {
        let mut chat = HomeChat {
            draft: "   ".into(),
            ..HomeChat::default()
        };
        assert_eq!(chat.submit(1), None);
        chat.draft = "eins".into();
        assert!(chat.submit(1).is_some());
        chat.draft = "zwei".into();
        assert_eq!(chat.submit(2), None, "one after the other");
        assert_eq!(chat.waiting.as_deref(), Some("eins"));
    }

    #[test]
    fn a_failure_gives_the_sentence_back() {
        let mut chat = HomeChat {
            draft: "Licht an".into(),
            ..HomeChat::default()
        };
        chat.submit(1);
        chat.hear(1, Event::Text("Das ".into()));
        assert!(chat.hear(1, Event::Failed(Failure::Refused)));
        assert!(chat.turns[0].has_failed);
        assert_eq!(chat.turns[0].answer, Failure::Refused.explain());
        assert_eq!(
            (chat.draft.as_str(), chat.partial.as_str()),
            ("Licht an", "")
        );
        assert_eq!(chat.waiting, None);
    }

    #[test]
    fn begins_anew_after_the_assistant_gave_up() {
        let mut chat = HomeChat::default();
        let mut fail = |number, failure: Failure| {
            chat.draft = "Drucker an".into();
            chat.submit(number);
            chat.hear(number, Event::Began("conv-1".into()));
            chat.hear(number, Event::Failed(failure));
            (chat.conversation.clone(), chat.turns.len())
        };
        let goes_on = Some("conv-1".to_string());
        assert_eq!(fail(1, Failure::Said("Oh no".into())), (goes_on, 1));
        assert_eq!(fail(2, Failure::GaveUp("Oh no".into())), (None, 2));
        assert!(chat.turns[1].has_failed);
        assert_eq!(chat.waiting, None, "it is not sent again");
        assert_eq!(chat.draft, "Drucker an");
    }

    #[test]
    fn late_answers_do_not_count() {
        let mut chat = HomeChat {
            draft: "Licht an".into(),
            ..HomeChat::default()
        };
        chat.submit(1);
        chat.call_off();
        assert_eq!((chat.draft.as_str(), &chat.waiting), ("Licht an", &None));
        assert!(!chat.hear(1, Event::Done("Das Licht ist an.".into())));
        chat.submit(2);
        assert!(!chat.hear(1, Event::Done("Das Licht ist an.".into())));
        assert!(chat.turns.is_empty());
        assert_eq!(chat.waiting.as_deref(), Some("Licht an"));
    }

    #[test]
    fn earlier_sentences_come_back() {
        let mut chat = HomeChat::default();
        for (i, sentence) in ["a", "b", "b", "c"].into_iter().enumerate() {
            said(&mut chat, i as u64, sentence, "ja");
        }
        chat.draft = "x".into();
        let mut steps = Vec::new();
        for _ in 0..4 {
            chat.older();
            steps.push(chat.draft.clone());
        }
        for _ in 0..4 {
            chat.newer();
            steps.push(chat.draft.clone());
        }
        assert_eq!(steps, ["c", "b", "a", "a", "b", "c", "x", "x"]);

        // After sending, it begins at the end again.
        chat.older();
        chat.older();
        said(&mut chat, 9, "d", "ja");
        chat.older();
        assert_eq!(chat.draft, "d");
        let mut empty = HomeChat {
            draft: "x".into(),
            ..HomeChat::default()
        };
        empty.older();
        assert_eq!(empty.draft, "x");
    }

    #[test]
    fn a_new_conversation() {
        let mut chat = HomeChat::default();
        said(&mut chat, 1, "Licht an", "ja");
        chat.hear(1, Event::Began("late".into()));
        chat.conversation = Some("conv-1".into());
        chat.draft = "und".into();
        chat.renew();
        assert!(chat.turns.is_empty());
        assert_eq!((&chat.conversation, chat.draft.as_str()), (&None, "und"));
        chat.older();
        assert_eq!(chat.draft, "Licht an");
    }

    #[test]
    fn keeps_the_last_fifty() {
        let mut chat = HomeChat::default();
        for i in 1..=60 {
            said(&mut chat, i, &format!("Satz {i}"), "ja");
        }
        assert_eq!(chat.turns.len(), 50);
        assert_eq!(chat.turns[0].sentence, "Satz 11");
    }

    #[test]
    fn offers_what_is_possible() {
        let mut chat = HomeChat::default();
        assert_eq!(keys(&chat), [("⏎", "send"), ("esc", "close")]);
        chat.draft = "Licht an".into();
        chat.submit(1);
        assert_eq!(keys(&chat), [("esc", "stop waiting")]);
        chat.hear(1, Event::Done("ja".into()));
        let usual = [("⏎", "send"), ("⌘N", "new"), ("esc", "close")];
        assert_eq!(keys(&chat), usual);
        chat.draft = "Licht aus".into();
        chat.submit(2);
        chat.hear(2, Event::Failed(Failure::Refused));
        let refused = [
            ("⏎", "send"),
            ("⌘N", "new"),
            ("⌘,", "settings"),
            ("esc", "close"),
        ];
        assert_eq!(keys(&chat), refused);
        // A new token helps here as well.
        chat.submit(3);
        chat.hear(3, Event::Failed(Failure::Keychain));
        assert_eq!(keys(&chat), refused);
        chat.submit(4);
        chat.hear(4, Event::Failed(Failure::Lost));
        assert_eq!(keys(&chat), usual);
    }
}
