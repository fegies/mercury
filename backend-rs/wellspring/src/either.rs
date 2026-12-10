use crate::Event;

/// Caller-chosen output wrapper for decisions committing more than one event type;
/// serializes transparently so event payloads and dimensions stay flat.
#[derive(Debug)]
pub enum Either<A, B> {
    A(A),
    B(B),
}

impl<A, B> Event for Either<A, B>
where
    A: Event,
    B: Event,
{
    fn event_type(&self) -> &'static str {
        match self {
            Self::A(event) => event.event_type(),
            Self::B(event) => event.event_type(),
        }
    }
}

impl<A, B> serde::Serialize for Either<A, B>
where
    A: Event,
    B: Event,
{
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::A(event) => event.serialize(serializer),
            Self::B(event) => event.serialize(serializer),
        }
    }
}

/// Caller-chosen output wrapper for decisions committing up to three event types;
/// serializes transparently so event payloads and dimensions stay flat.
#[derive(Debug)]
pub enum Either3<A, B, C> {
    A(A),
    B(B),
    C(C),
}

impl<A, B, C> Event for Either3<A, B, C>
where
    A: Event,
    B: Event,
    C: Event,
{
    fn event_type(&self) -> &'static str {
        match self {
            Self::A(event) => event.event_type(),
            Self::B(event) => event.event_type(),
            Self::C(event) => event.event_type(),
        }
    }
}

impl<A, B, C> serde::Serialize for Either3<A, B, C>
where
    A: Event,
    B: Event,
    C: Event,
{
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::A(event) => event.serialize(serializer),
            Self::B(event) => event.serialize(serializer),
            Self::C(event) => event.serialize(serializer),
        }
    }
}
