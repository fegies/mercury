use uuid::Uuid;

use wellspring::{Decision, DecisionResult};

use appcore::UserUpdated;
use appcore::evaluators::{ProvisionUser, ProvisionUserInput};

use super::row;
use crate::infrastructure::{fold_rows, user_created};

fn valid_input(
    existing_user_id: Option<Uuid>,
    issuer: &str,
    subject: &str,
    name: &str,
    email: Option<&str>,
    picture: Option<&str>,
    role: Option<&str>,
) -> ProvisionUserInput {
    ProvisionUserInput {
        existing_user_id,
        issuer: issuer.into(),
        subject: subject.into(),
        name: name.into(),
        email: email.map(Into::into),
        profile_picture_url: picture.map(Into::into),
        role: role.map(Into::into),
    }
}

fn valid(
    existing_user_id: Option<Uuid>,
    issuer: &str,
    subject: &str,
    name: &str,
    email: Option<&str>,
    picture: Option<&str>,
    role: Option<&str>,
) -> ProvisionUser {
    ProvisionUser::new(valid_input(
        existing_user_id,
        issuer,
        subject,
        name,
        email,
        picture,
        role,
    ))
}

#[test]
fn step_new_identity_emits_user_created_with_new_id() {
    let input = valid_input(
        None,
        "https://idp.example.org",
        "sub-1",
        "Jane Doe",
        Some("jane@example.org"),
        Some("https://pic"),
        Some("Admin"),
    );
    let evaluator = ProvisionUser::new(input.clone());

    let DecisionResult::Accept { output, events } = evaluator.decide(fold_rows(&[]).unwrap(), &[])
    else {
        panic!("expected accept");
    };

    let events: Vec<_> = events.into_iter().collect();
    let wellspring::Either3::C(created) = &events[0] else {
        panic!("expected UserCreated");
    };
    assert_eq!(events.len(), 1);
    assert_eq!(output.user_id, created.user_id);
    assert_eq!(created.oid_iss, input.issuer);
    assert_eq!(created.oid_sub, input.subject);
    assert_eq!(created.name, "Jane Doe");
    assert_eq!(created.email.as_deref(), Some("jane@example.org"));
    assert_eq!(created.profile_picture_url.as_deref(), Some("https://pic"));
    assert_eq!(created.role.as_deref(), Some("Admin"));
}

#[test]
fn step_existing_identity_unchanged_appends_nothing() {
    let existing = user_created(
        Uuid::new_v4(),
        "https://idp.example.org",
        "sub-1",
        "Jane Doe",
        Some("user@example.org"),
        None,
        None,
    );
    let input = valid_input(
        None,
        existing.oid_iss.as_str(),
        existing.oid_sub.as_str(),
        existing.name.as_str(),
        existing.email.as_deref(),
        existing.profile_picture_url.as_deref(),
        existing.role.as_deref(),
    );
    let evaluator = ProvisionUser::new(input);

    let DecisionResult::Accept { output, events } =
        evaluator.decide(fold_rows(&[row(&existing, 1)]).unwrap(), &[])
    else {
        panic!("expected accept");
    };

    assert_eq!(output.user_id, existing.user_id);
    assert_eq!(events.len(), 0);
}

#[test]
fn step_changed_name_and_email_emits_single_user_updated_with_deltas() {
    let existing = user_created(
        Uuid::new_v4(),
        "https://idp.example.org",
        "sub-1",
        "Jane Doe",
        Some("user@example.org"),
        None,
        None,
    );
    let evaluator = valid(
        None,
        existing.oid_iss.as_str(),
        existing.oid_sub.as_str(),
        "Jane Smith",
        Some("jane.smith@example.org"),
        existing.profile_picture_url.as_deref(),
        existing.role.as_deref(),
    );

    let DecisionResult::Accept { output, events } =
        evaluator.decide(fold_rows(&[row(&existing, 1)]).unwrap(), &[])
    else {
        panic!("expected accept");
    };

    let events: Vec<_> = events.into_iter().collect();
    let wellspring::Either3::A(updated) = &events[0] else {
        panic!("expected UserUpdated");
    };
    assert_eq!(events.len(), 1);
    assert_eq!(output.user_id, existing.user_id);
    assert_eq!(updated.user_id, existing.user_id);
    assert_eq!(updated.name.as_deref(), Some("Jane Smith"));
    assert_eq!(updated.email.as_deref(), Some("jane.smith@example.org"));
    assert_eq!(updated.profile_picture_url, None);
}

#[test]
fn step_changed_role_emits_user_role_changed() {
    let existing = user_created(
        Uuid::new_v4(),
        "https://idp.example.org",
        "sub-1",
        "Jane Doe",
        Some("user@example.org"),
        None,
        Some("Admin"),
    );
    let input = valid_input(
        None,
        existing.oid_iss.as_str(),
        existing.oid_sub.as_str(),
        existing.name.as_str(),
        existing.email.as_deref(),
        existing.profile_picture_url.as_deref(),
        None,
    );
    let evaluator = ProvisionUser::new(input);

    let DecisionResult::Accept { output, events } =
        evaluator.decide(fold_rows(&[row(&existing, 1)]).unwrap(), &[])
    else {
        panic!("expected accept");
    };

    let events: Vec<_> = events.into_iter().collect();
    let wellspring::Either3::B(role_changed) = &events[0] else {
        panic!("expected UserRoleChanged");
    };
    assert_eq!(events.len(), 1);
    assert_eq!(output.user_id, existing.user_id);
    assert_eq!(role_changed.user_id, existing.user_id);
    assert_eq!(role_changed.role, None);
}

#[test]
fn step_replay_after_updates_computes_deltas_against_folded_state() {
    let existing = user_created(
        Uuid::new_v4(),
        "https://idp.example.org",
        "sub-1",
        "Jane Doe",
        Some("user@example.org"),
        None,
        None,
    );
    let renamed = UserUpdated {
        user_id: existing.user_id,
        name: Some("Jane Smith".into()),
        email: None,
        profile_picture_url: None,
    };
    let evaluator = valid(
        None,
        existing.oid_iss.as_str(),
        existing.oid_sub.as_str(),
        "Jane Smith",
        existing.email.as_deref(),
        None,
        None,
    );

    let DecisionResult::Accept { events, .. } = evaluator.decide(
        fold_rows(&[row(&existing, 1), row(&renamed, 2)]).unwrap(),
        &[],
    ) else {
        panic!("expected accept");
    };

    assert_eq!(events.len(), 0);
}

#[test]
fn initial_selector_unknown_identity_matches_only_user_created_of_given_identity() {
    let input = valid_input(
        None,
        "https://idp.example.org",
        "sub-1",
        "Jane Doe",
        Some("user@example.org"),
        None,
        None,
    );
    let evaluator = ProvisionUser::new(input.clone());

    let mut selectors = evaluator.initial_selector().into_iter();
    let selector = selectors.next().unwrap();

    let matching = user_created(
        Uuid::new_v4(),
        input.issuer.as_str(),
        input.subject.as_str(),
        "Jane",
        None,
        None,
        None,
    );
    let other_subject = user_created(
        Uuid::new_v4(),
        input.issuer.as_str(),
        "other-sub",
        "Other",
        None,
        None,
        None,
    );
    let update = UserUpdated {
        user_id: matching.user_id,
        name: Some("Jane Smith".into()),
        email: None,
        profile_picture_url: None,
    };

    let store_rows = [
        crate::infrastructure::StoredRow::new(&matching, 1),
        crate::infrastructure::StoredRow::new(&other_subject, 2),
        crate::infrastructure::StoredRow::new(&update, 3),
    ];
    assert!(crate::infrastructure::matches(
        &store_rows[0],
        std::slice::from_ref(&(&selector as &dyn wellspring::EventSelector))
    ));
    assert!(!crate::infrastructure::matches(
        &store_rows[1],
        std::slice::from_ref(&(&selector as &dyn wellspring::EventSelector))
    ));
    assert!(!crate::infrastructure::matches(
        &store_rows[2],
        std::slice::from_ref(&(&selector as &dyn wellspring::EventSelector))
    ));
}

#[test]
fn initial_selector_known_user_id_matches_all_events_of_that_user() {
    let user_id = Uuid::new_v4();
    let input = valid_input(
        Some(user_id),
        "https://idp.example.org",
        "sub-1",
        "Jane Doe",
        Some("user@example.org"),
        None,
        None,
    );
    let evaluator = ProvisionUser::new(input);

    let mut selectors = evaluator.initial_selector().into_iter();
    let selector = selectors.next().unwrap();

    let created = user_created(
        user_id,
        "https://other-idp.example.org",
        "sub-9",
        "Jane",
        None,
        None,
        None,
    );
    let update = UserUpdated {
        user_id,
        name: Some("Jane Smith".into()),
        email: None,
        profile_picture_url: None,
    };
    let other_user = UserUpdated {
        user_id: Uuid::new_v4(),
        name: Some("Other".into()),
        email: None,
        profile_picture_url: None,
    };

    let store_rows = [
        crate::infrastructure::StoredRow::new(&created, 1),
        crate::infrastructure::StoredRow::new(&update, 2),
        crate::infrastructure::StoredRow::new(&other_user, 3),
    ];
    assert!(crate::infrastructure::matches(
        &store_rows[0],
        std::slice::from_ref(&(&selector as &dyn wellspring::EventSelector))
    ));
    assert!(crate::infrastructure::matches(
        &store_rows[1],
        std::slice::from_ref(&(&selector as &dyn wellspring::EventSelector))
    ));
    assert!(!crate::infrastructure::matches(
        &store_rows[2],
        std::slice::from_ref(&(&selector as &dyn wellspring::EventSelector))
    ));
}

#[test]
fn step_missing_issuer_throws_invariant_violation() {
    let input = ProvisionUserInput {
        existing_user_id: None,
        issuer: String::new(),
        subject: "sub-1".into(),
        name: "Jane Doe".into(),
        email: None,
        profile_picture_url: None,
        role: None,
    };
    let evaluator = ProvisionUser::new(input);

    let DecisionResult::Reject(..) = evaluator.decide(fold_rows(&[]).unwrap(), &[]) else {
        panic!("expected reject");
    };
}

#[test]
fn step_missing_subject_throws_invariant_violation() {
    let input = ProvisionUserInput {
        existing_user_id: None,
        issuer: "https://idp.example.org".into(),
        subject: String::new(),
        name: "Jane Doe".into(),
        email: None,
        profile_picture_url: None,
        role: None,
    };
    let evaluator = ProvisionUser::new(input);

    let DecisionResult::Reject(..) = evaluator.decide(fold_rows(&[]).unwrap(), &[]) else {
        panic!("expected reject");
    };
}

#[test]
fn step_empty_name_throws_invariant_violation() {
    let input = valid_input(
        None,
        "https://idp.example.org",
        "sub-1",
        "",
        None,
        None,
        None,
    );
    let evaluator = ProvisionUser::new(input);

    let DecisionResult::Reject(reason) = evaluator.decide(fold_rows(&[]).unwrap(), &[]) else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Name must be non-empty.");
}
