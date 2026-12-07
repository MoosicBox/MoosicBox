//! Secret form authentication.
//!
//! A source that signs in with something the user pastes or types, rather
//! than a username and password or a device approval, describes a form of
//! labelled fields with [`SecretAuth`]: a cookies file pasted into a
//! multiline field, an API key, and so on. Clients render the fields from
//! [`SecretAuth::fields`] and send the values back by field name; the source's
//! handler checks them and says whether they sign in.
//!
//! A secret field's value is never given back out: a client only learns which
//! fields there are.

use std::{collections::BTreeMap, future::Future, pin::Pin, sync::Arc};

use crate::{Auth, Error};

type BoxError = Box<dyn std::error::Error + Send>;

type BoxFuture<T> = Pin<Box<dyn Future<Output = Result<T, BoxError>> + Send>>;

type SubmitHandler = Arc<dyn Fn(BTreeMap<String, String>) -> BoxFuture<bool> + Send + Sync>;

/// The field name a client uses to say which auth kind it sends, so no field
/// may take it.
pub const RESERVED_FIELD_NAME: &str = "type";

/// One labelled field of a secret form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretField {
    /// What the value is sent as.
    pub name: String,
    /// What the field is called.
    pub label: String,
    /// What to put in it, such as where to find it.
    pub description: Option<String>,
    /// A hint shown in the empty field.
    pub placeholder: Option<String>,
    /// Whether the value spans lines, such as a pasted cookies file.
    pub multiline: bool,
    /// Whether the value is hidden while typed and never shown again.
    pub secret: bool,
    /// Whether the form can't be sent without it.
    pub required: bool,
}

impl SecretField {
    /// A required, secret, single-line field.
    #[must_use]
    pub fn new(name: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            label: label.into(),
            description: None,
            placeholder: None,
            multiline: false,
            secret: true,
            required: true,
        }
    }

    /// Says what to put in the field.
    #[must_use]
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Sets the hint shown in the empty field.
    #[must_use]
    pub fn with_placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = Some(placeholder.into());
        self
    }

    /// Makes the value span lines.
    #[must_use]
    pub const fn multiline(mut self) -> Self {
        self.multiline = true;
        self
    }

    /// Makes the value shown while typed: it isn't secret.
    #[must_use]
    pub const fn visible(mut self) -> Self {
        self.secret = false;
        self
    }

    /// Lets the form be sent without the field.
    #[must_use]
    pub const fn optional(mut self) -> Self {
        self.required = false;
        self
    }
}

/// Why a filled-in secret form was refused before reaching its source.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SecretFormError {
    /// A required field was missing or blank.
    #[error("{0} is required")]
    MissingField(String),
    /// A value was sent for a field the form doesn't have.
    #[error("Unknown field: {0}")]
    UnknownField(String),
}

/// Builder for [`SecretAuth`].
#[derive(Clone, Default)]
pub struct SecretAuthBuilder {
    instructions: Option<String>,
    fields: Vec<SecretField>,
    handler: Option<SubmitHandler>,
}

impl std::fmt::Debug for SecretAuthBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretAuthBuilder")
            .field("instructions", &self.instructions)
            .field("fields", &self.fields)
            .finish_non_exhaustive()
    }
}

impl SecretAuthBuilder {
    /// Creates a new builder.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            instructions: None,
            fields: vec![],
            handler: None,
        }
    }

    /// Sets what the form is for, shown above its fields.
    #[must_use]
    pub fn with_instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());
        self
    }

    /// Adds a field, after the ones already added.
    #[must_use]
    pub fn with_field(mut self, field: SecretField) -> Self {
        self.fields.push(field);
        self
    }

    /// Sets the handler that checks the values, by field name, and says
    /// whether they sign in. It only sees fields that have a value.
    #[must_use]
    pub fn with_handler<
        Fut: Future<Output = Result<bool, BoxError>> + Send + 'static,
        Func: Fn(BTreeMap<String, String>) -> Fut + Send + Sync + 'static,
    >(
        mut self,
        handler: Func,
    ) -> Self {
        self.handler = Some(Arc::new(move |values| Box::pin(handler(values))));
        self
    }

    /// Builds the secret form authentication.
    ///
    /// # Errors
    ///
    /// * [`Error::MissingHandler`] if no handler was set
    /// * [`Error::InvalidConfiguration`] if there are no fields, a field has
    ///   no name, two fields share a name, or a field is named
    ///   [`RESERVED_FIELD_NAME`]
    pub fn build(self) -> Result<SecretAuth, Error> {
        let handler = self.handler.ok_or(Error::MissingHandler("secret submit"))?;

        if self.fields.is_empty() {
            return Err(Error::InvalidConfiguration(
                "a secret form needs at least one field".to_string(),
            ));
        }
        let mut names = std::collections::BTreeSet::new();
        for field in &self.fields {
            if field.name.trim().is_empty() {
                return Err(Error::InvalidConfiguration(
                    "a secret form field needs a name".to_string(),
                ));
            }
            if field.name == RESERVED_FIELD_NAME {
                return Err(Error::InvalidConfiguration(format!(
                    "a secret form field can't be named '{RESERVED_FIELD_NAME}'"
                )));
            }
            if !names.insert(field.name.as_str()) {
                return Err(Error::InvalidConfiguration(format!(
                    "two secret form fields are named '{}'",
                    field.name
                )));
            }
        }

        Ok(SecretAuth {
            instructions: self.instructions,
            fields: self.fields,
            handler,
        })
    }
}

/// Authentication by a form of labelled secret fields.
#[derive(Clone)]
pub struct SecretAuth {
    instructions: Option<String>,
    fields: Vec<SecretField>,
    handler: SubmitHandler,
}

impl std::fmt::Debug for SecretAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretAuth")
            .field("instructions", &self.instructions)
            .field("fields", &self.fields)
            .finish_non_exhaustive()
    }
}

impl From<SecretAuth> for Auth {
    fn from(value: SecretAuth) -> Self {
        Self::Secret(value)
    }
}

impl SecretAuth {
    /// Creates a new builder.
    #[must_use]
    pub const fn builder() -> SecretAuthBuilder {
        SecretAuthBuilder::new()
    }

    /// What the form is for, shown above its fields.
    #[must_use]
    pub fn instructions(&self) -> Option<&str> {
        self.instructions.as_deref()
    }

    /// The form's fields, in order.
    #[must_use]
    pub fn fields(&self) -> &[SecretField] {
        &self.fields
    }

    /// Checks filled-in values against the form: every value names a field,
    /// and every required field has a value that isn't blank. Blank values of
    /// optional fields are left out of what it returns; the others are kept
    /// as sent (a pasted file keeps its line breaks).
    ///
    /// # Errors
    ///
    /// * [`SecretFormError::UnknownField`] if a value names no field
    /// * [`SecretFormError::MissingField`] if a required field is missing or
    ///   blank
    pub fn validate(
        &self,
        values: BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, String>, SecretFormError> {
        if let Some(unknown) = values
            .keys()
            .find(|name| !self.fields.iter().any(|field| &field.name == *name))
        {
            return Err(SecretFormError::UnknownField(unknown.clone()));
        }

        let mut values = values;
        values.retain(|_, value| !value.trim().is_empty());

        if let Some(missing) = self
            .fields
            .iter()
            .find(|field| field.required && !values.contains_key(&field.name))
        {
            return Err(SecretFormError::MissingField(missing.label.clone()));
        }

        Ok(values)
    }

    /// Checks the values against the form, then hands them to the source,
    /// which says whether they sign in.
    ///
    /// # Errors
    ///
    /// * If the values don't fit the form (see [`Self::validate`])
    /// * If the source fails to check them
    pub async fn submit(&self, values: BTreeMap<String, String>) -> Result<bool, BoxError> {
        let values = self.validate(values).map_err(|e| Box::new(e) as BoxError)?;

        (self.handler)(values).await
    }
}

#[cfg(test)]
mod test {
    use std::{
        collections::BTreeMap,
        sync::{Arc, Mutex},
    };

    use pretty_assertions::assert_eq;

    use super::{SecretAuth, SecretField, SecretFormError};
    use crate::Error;

    fn values(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
            .collect()
    }

    fn cookies_form() -> SecretAuth {
        SecretAuth::builder()
            .with_instructions("Paste a cookies.txt exported from a signed-in browser")
            .with_field(
                SecretField::new("cookies", "Cookies")
                    .multiline()
                    .with_placeholder("# Netscape HTTP Cookie File"),
            )
            .with_field(
                SecretField::new("po_token", "PO token")
                    .optional()
                    .visible(),
            )
            .with_handler(|values| async move { Ok(values.contains_key("cookies")) })
            .build()
            .unwrap()
    }

    #[test_log::test]
    fn a_new_field_is_a_required_single_line_secret() {
        let field = SecretField::new("key", "API key");

        assert_eq!(
            field,
            SecretField {
                name: "key".to_string(),
                label: "API key".to_string(),
                description: None,
                placeholder: None,
                multiline: false,
                secret: true,
                required: true,
            }
        );
    }

    #[test_log::test]
    fn field_builders_set_each_part() {
        let field = SecretField::new("cookies", "Cookies")
            .with_description("From your browser")
            .with_placeholder("# Netscape")
            .multiline()
            .visible()
            .optional();

        assert_eq!(field.description.as_deref(), Some("From your browser"));
        assert_eq!(field.placeholder.as_deref(), Some("# Netscape"));
        assert!(field.multiline);
        assert!(!field.secret);
        assert!(!field.required);
    }

    #[test_log::test]
    fn the_form_keeps_its_fields_in_order_and_its_instructions() {
        let form = cookies_form();

        assert_eq!(
            form.fields()
                .iter()
                .map(|field| field.name.as_str())
                .collect::<Vec<_>>(),
            vec!["cookies", "po_token"]
        );
        assert_eq!(
            form.instructions(),
            Some("Paste a cookies.txt exported from a signed-in browser")
        );
    }

    #[test_log::test]
    fn building_without_a_handler_fails() {
        let result = SecretAuth::builder()
            .with_field(SecretField::new("key", "Key"))
            .build();

        assert!(matches!(result, Err(Error::MissingHandler(_))));
    }

    #[test_log::test]
    fn building_without_fields_fails() {
        let result = SecretAuth::builder()
            .with_handler(|_| async { Ok(true) })
            .build();

        assert!(matches!(result, Err(Error::InvalidConfiguration(_))));
    }

    #[test_log::test]
    fn building_with_a_duplicate_blank_or_reserved_name_fails() {
        for fields in [
            vec![
                SecretField::new("key", "Key"),
                SecretField::new("key", "Key 2"),
            ],
            vec![SecretField::new(" ", "Blank")],
            vec![SecretField::new("type", "Type")],
        ] {
            let mut builder = SecretAuth::builder().with_handler(|_| async { Ok(true) });
            for field in fields {
                builder = builder.with_field(field);
            }

            assert!(
                matches!(builder.clone().build(), Err(Error::InvalidConfiguration(_))),
                "{builder:?}"
            );
        }
    }

    #[test_log::test]
    fn validation_keeps_multiline_values_as_sent_and_drops_blank_optional_ones() {
        let cookies = "# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t0\tSID\tabc\n";

        let validated = cookies_form()
            .validate(values(&[("cookies", cookies), ("po_token", "  ")]))
            .unwrap();

        assert_eq!(validated, values(&[("cookies", cookies)]));
    }

    #[test_log::test]
    fn validation_refuses_a_missing_or_blank_required_field() {
        let form = cookies_form();

        assert_eq!(
            form.validate(values(&[("po_token", "x")])),
            Err(SecretFormError::MissingField("Cookies".to_string()))
        );
        assert_eq!(
            form.validate(values(&[("cookies", "\n  \n")])),
            Err(SecretFormError::MissingField("Cookies".to_string()))
        );
    }

    #[test_log::test]
    fn validation_refuses_an_unknown_field() {
        assert_eq!(
            cookies_form().validate(values(&[("cookies", "x"), ("password", "y")])),
            Err(SecretFormError::UnknownField("password".to_string()))
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn submit_hands_the_validated_values_to_the_source() {
        let seen = Arc::new(Mutex::new(None));
        let form = SecretAuth::builder()
            .with_field(SecretField::new("key", "Key"))
            .with_field(SecretField::new("region", "Region").optional().visible())
            .with_handler({
                let seen = Arc::clone(&seen);
                move |values| {
                    *seen.lock().unwrap() = Some(values);
                    async { Ok(true) }
                }
            })
            .build()
            .unwrap();

        assert!(
            form.submit(values(&[("key", "secret"), ("region", "")]))
                .await
                .unwrap()
        );
        assert_eq!(
            seen.lock().unwrap().clone(),
            Some(values(&[("key", "secret")]))
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn submit_does_not_reach_the_source_with_invalid_values() {
        let reached = Arc::new(Mutex::new(false));
        let form = SecretAuth::builder()
            .with_field(SecretField::new("key", "Key"))
            .with_handler({
                let reached = Arc::clone(&reached);
                move |_| {
                    *reached.lock().unwrap() = true;
                    async { Ok(true) }
                }
            })
            .build()
            .unwrap();

        let error = form.submit(BTreeMap::new()).await.unwrap_err();

        assert_eq!(error.to_string(), "Key is required");
        assert!(!*reached.lock().unwrap());
    }

    #[test_log::test(switchy_async::test)]
    async fn submit_passes_on_the_source_rejecting_or_failing() {
        let rejecting = SecretAuth::builder()
            .with_field(SecretField::new("key", "Key"))
            .with_handler(|_| async { Ok(false) })
            .build()
            .unwrap();
        assert!(!rejecting.submit(values(&[("key", "x")])).await.unwrap());

        let failing = SecretAuth::builder()
            .with_field(SecretField::new("key", "Key"))
            .with_handler(|_| async {
                Err(Box::new(std::io::Error::other("unreachable"))
                    as Box<dyn std::error::Error + Send>)
            })
            .build()
            .unwrap();
        assert_eq!(
            failing
                .submit(values(&[("key", "x")]))
                .await
                .unwrap_err()
                .to_string(),
            "unreachable"
        );
    }
}
