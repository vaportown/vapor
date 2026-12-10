// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Vocabulary for programs that describe Vapor commands and read Vapor events.
//! The types perform no I/O. Constructing a command only describes its arguments.

#![forbid(unsafe_code)]

/// A command and its arguments, ready to include in a request or an effect.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Command<T> {
    command: &'static str,
    pub args: T,
}

impl<T> Command<T> {
    pub fn name(&self) -> &'static str {
        self.command
    }
}

// A present JSON argument may itself be null. Serde's usual Option<Value>
// collapses that into a missing field, changing a state.set or record.write.
fn present_value<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<serde_json::Value>, D::Error> {
    <serde_json::Value as serde::Deserialize>::deserialize(deserializer).map(Some)
}

// A newer producer may send an additive name to an older reader. Keep the wire
// spelling so reading and writing it again preserves that name.
macro_rules! vocabulary_enum {
    ($name:ident { $( $variant:ident => $word:literal, )* }) => {
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[non_exhaustive]
        pub enum $name {
            $( $variant, )*
            Unknown(String),
        }

        impl $name {
            pub fn as_str(&self) -> &str {
                match self {
                    $( Self::$variant => $word, )*
                    Self::Unknown(word) => word,
                }
            }
        }

        impl From<String> for $name {
            fn from(word: String) -> Self {
                match word.as_str() {
                    $( $word => Self::$variant, )*
                    _ => Self::Unknown(word),
                }
            }
        }

        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                <String as serde::Deserialize>::deserialize(deserializer).map(Self::from)
            }
        }
    };
}

include!("generated.rs");
