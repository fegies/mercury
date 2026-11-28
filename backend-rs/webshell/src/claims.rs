use std::collections::BTreeMap;

// Mirrors the grouped-claims shape the C# /api/login endpoint builds from the
// authenticated principal: one issuer plus claims grouped by type, each type
// holding its values in claim order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claims {
    pub issuer: String,
    entries: BTreeMap<String, Vec<String>>,
}

impl Claims {
    pub fn new(issuer: impl Into<String>) -> Self {
        Self {
            issuer: issuer.into(),
            entries: BTreeMap::new(),
        }
    }

    pub fn add(&mut self, r#type: impl Into<String>, value: impl Into<String>) {
        self.entries
            .entry(r#type.into())
            .or_default()
            .push(value.into());
    }

    pub fn first(&self, r#type: &str) -> Option<&str> {
        self.entries
            .get(r#type)
            .and_then(|values| values.first())
            .map(String::as_str)
    }

    pub fn all(&self, r#type: &str) -> &[String] {
        self.entries.get(r#type).map(Vec::as_slice).unwrap_or(&[])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claims(entries: &[(&str, &str)]) -> Claims {
        let mut claims = Claims::new("https://issuer.example");
        for (r#type, value) in entries {
            claims.add(*r#type, *value);
        }
        claims
    }

    #[test]
    fn first_returns_the_earliest_value_of_a_type() {
        let claims = claims(&[("roles", "role.user"), ("roles", "role.admin")]);
        assert_eq!(claims.first("roles"), Some("role.user"));
        assert_eq!(claims.first("sub"), None);
    }

    #[test]
    fn all_groups_multi_valued_claims_in_insertion_order() {
        let claims = claims(&[
            ("roles", "role.user"),
            ("roles", "role.admin"),
            ("roles", "role.guest"),
        ]);
        assert_eq!(
            claims.all("roles"),
            ["role.user", "role.admin", "role.guest"]
        );
    }

    #[test]
    fn all_treats_absent_types_as_empty() {
        let claims = claims(&[]);
        assert!(claims.all("roles").is_empty());
        assert_eq!(claims.first("roles"), None);
    }
}
