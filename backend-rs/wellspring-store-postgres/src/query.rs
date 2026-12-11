use std::fmt::Write;

use tokio_postgres::types::{Json, ToSql, Type};

use crate::{PostgresStoreErr, scalar_extraction::LockKeysBuilder};

pub struct CompiledCondition<'a> {
    pub query: String,
    pub parameters: Vec<Parameter<'a>>,
    pub lock_keys: LockKeysBuilder,
    /// Set when any `NotIn` clause was compiled. The match set of such a
    /// condition is not monotone (a row can flip out when the inner set
    /// grows), so the commit re-check must verify set identity, not just
    /// the head boundary.
    pub contains_not_in: bool,
}

pub fn build_query<'a>(
    selectors: &'a [&'a dyn wellspring::EventSelector],
) -> Result<CompiledCondition<'a>, PostgresStoreErr> {
    let mut builder = CompiledCondition {
        query: String::new(),
        parameters: Vec::new(),
        lock_keys: LockKeysBuilder::default(),
        contains_not_in: false,
    };
    builder.build(selectors, 0)?;

    Ok(builder)
}

impl<'a> CompiledCondition<'a> {
    fn build(
        &mut self,
        selectors: &[&'a dyn wellspring::EventSelector],
        depth: usize,
    ) -> Result<(), PostgresStoreErr> {
        if depth >= 8 {
            return Err(PostgresStoreErr::MaxSelectorDepthExceeded);
        }

        if selectors.is_empty() {
            self.query.push_str("FALSE");
            return Ok(());
        }

        let mut first = true;

        for selector in selectors {
            if first {
                first = false;
            } else {
                self.query.push_str(" OR ");
            }
            self.query.push('(');

            let mut smuggled_error = Ok(());
            selector.read(&mut |types, dimensions| {
                let mut first = true;
                if !types.is_empty() {
                    first = false;
                    _ = write!(
                        &mut self.query,
                        "event_type = ANY(${})",
                        self.parameters.len() + 1
                    );
                    self.parameters.push(ParameterCore::Types(types).into());
                }

                for dimension in dimensions {
                    if first {
                        first = false;
                    } else {
                        self.query.push_str(" AND ");
                    }
                    match dimension {
                        wellspring::DimensionQueryClause::ExactSubsetMatch(subset) => {
                            _ =  write!(&mut self.query, "payload @> ${}", self.parameters.len() + 1);
                            self.lock_keys.append_dimension(subset);
                            self.parameters.push(Parameter::json(subset).into());
                        }
                        wellspring::DimensionQueryClause::LessThan { dimension, value } => {
                            _ = write!(
                                &mut self.query,
                                "(payload -> ${}) < ${}",
                                self.parameters.len() + 1,
                                self.parameters.len() + 2
                            );
                            self.lock_keys.push_conflicting_dimension(dimension.as_bytes());
                            self.parameters.push(ParameterCore::Text(dimension).into());
                            self.parameters.push(Parameter::json(value).into());
                        }
                        wellspring::DimensionQueryClause::InsertedBefore(boundary) => {
                            // A time bound is not expressible as a payload field
                            // hash, so it contributes no lock keys; a committing
                            // decision relying on it rides on the head boundary
                            // and the set digest instead.
                            _ = write!(
                                &mut self.query,
                                "insertion_time < ${}",
                                self.parameters.len() + 1
                            );
                            self.parameters
                                .push(ParameterCore::Timestamp(boundary).into());
                        }
                        wellspring::DimensionQueryClause::NotIn { linking_dimension, subset } => {
                            self.contains_not_in = true;
                            _ = write!(&mut self.query,
                                "(payload -> ${}) not in (select (payload -> ${}) from app_events where (",
                                self.parameters.len() + 1, self.parameters.len() + 1); // this is intentional, we want to refer to the dimension parameter twice to establish the link
                            self.parameters.push(ParameterCore::Text(linking_dimension).into());
                            // no need for lock keys for the dimension, we already have the inner query

                            smuggled_error = self.build(&[subset], depth + 1);
                            self.query.push_str("))");
                            if smuggled_error.is_err() {
                                return;
                            }
                        },
                    }
                }
            });
            smuggled_error?;

            self.query.push(')');
        }

        Ok(())
    }
}

pub struct Parameter<'a> {
    core: ParameterCore<'a>,
}

impl<'a> From<ParameterCore<'a>> for Parameter<'a> {
    fn from(value: ParameterCore<'a>) -> Self {
        Self { core: value }
    }
}

enum ParameterCore<'a> {
    Types(&'a [&'a str]),
    Text(&'a str),
    Timestamp(time::OffsetDateTime),
    Json(Json<JsonWrapper<'a>>),
}

impl<'a> Parameter<'a> {
    pub fn json(json: &'a dyn erased_serde::Serialize) -> Self {
        Parameter {
            core: ParameterCore::Json(Json(JsonWrapper { inner: json })),
        }
    }

    pub fn as_sql(&'a self) -> (&'a dyn ToSql, Type) {
        match &self.core {
            ParameterCore::Json(serialize) => (serialize, Type::JSONB),
            ParameterCore::Types(items) => (items, Type::TEXT_ARRAY),
            ParameterCore::Text(text) => (text, Type::TEXT),
            ParameterCore::Timestamp(boundary) => (boundary, Type::TIMESTAMPTZ),
        }
    }
}

struct JsonWrapper<'a> {
    inner: &'a dyn erased_serde::Serialize,
}
impl serde::Serialize for JsonWrapper<'_> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.inner.serialize(serializer)
    }
}
impl core::fmt::Debug for JsonWrapper<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JsonWrapper")
            .field("inner", &serde_json::to_string(self.inner))
            .finish()
    }
}
