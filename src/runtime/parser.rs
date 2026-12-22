use serde_json::Value;

use super::lines::{Sealed, Span};
use super::{Runtime, Turn, acp, agy, claude, codex, omp, opencode, pi};

impl Runtime {
    pub fn parser(self) -> Parser {
        match self {
            Self::Agy => Parser::Agy(agy::Parser::default()),
            Self::Claude => Parser::Claude(claude::Parser::default()),
            Self::Codex => Parser::Codex(codex::Parser::default()),
            Self::Pi => Parser::Pi(pi::Parser::default()),
            Self::Omp => Parser::Omp(omp::Parser::default()),
            Self::OpenCode => Parser::OpenCode(opencode::Parser::default()),
            Self::Acp => Parser::Acp(acp::Parser::default()),
        }
    }
}

pub enum Parser {
    Agy(agy::Parser),
    Claude(claude::Parser),
    Codex(codex::Parser),
    Pi(pi::Parser),
    Omp(omp::Parser),
    OpenCode(opencode::Parser),
    Acp(acp::Parser),
}

impl Parser {
    pub fn feed(&mut self, record: &Value, span: Span, sealed: &mut Vec<Sealed>) {
        match self {
            Self::Agy(p) => p.feed(record, span, sealed),
            Self::Claude(p) => p.feed(record, span, sealed),
            Self::Codex(p) => p.feed(record, span, sealed),
            Self::Pi(p) => p.feed(record, span, sealed),
            Self::Omp(p) => p.feed(record, span, sealed),
            Self::OpenCode(p) => p.feed(record, span, sealed),
            Self::Acp(p) => p.feed(record, span, sealed),
        }
    }

    pub fn turn(&self) -> Turn {
        match self {
            Self::Agy(p) => p.turn(),
            Self::Claude(p) => p.turn(),
            Self::Codex(p) => p.turn(),
            Self::Pi(p) => p.turn(),
            Self::Omp(p) => p.turn(),
            Self::OpenCode(p) => p.turn(),
            Self::Acp(p) => p.turn(),
        }
    }
}
