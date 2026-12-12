use dayz_bootstrap::{
    AttemptError, ContinuationStatus, FactoryAdmissionError, FactoryAdmissionOutcome, SessionState,
    admit, preflight,
};
use dayz_enforce::dispatcher::{CallerProfile, DispatcherSession};
use dayz_enforce::mission_entry::factory::controlled::{InitializerLimits, InitializerPolicy};
use dayz_enforce::mission_entry::factory::{ConstructionBoundary, FactoryLimits};
use dayz_enforce::mission_entry::{
    ControlledMissionHost, MissionDate, MissionExecutionStatus, MissionHostOperation,
    MissionLimits, MissionOrigin, MissionPrepareLimits, MissionTraceEvent,
};
use dayz_world::DisposableWorld;
use sha2::{Digest, Sha256};
use std::path::PathBuf;

#[test]
#[ignore = "requires pinned original inputs"]
fn registration_sequence_retains_source_types_and_partial_failures_in_world_scope() {
    use dayz_bootstrap::ScopedCallerPolicy;
    use dayz_enforce::plugin_partial::lifecycle::{LifecycleError, LifecyclePolicy};
    use dayz_enforce::plugin_partial::sequence::{
        CompileProfile, SequenceErrorKind, SequenceLimits, SourceCatalog,
    };
    use dayz_enforce::plugin_partial::{Limits, Policy, RoleFacts};
    let root = PathBuf::from(std::env::var_os("DAYZ_C45_REFERENCE").expect("reference root"));
    let bin = std::fs::read(root.join("dta/bin.pbo")).unwrap();
    let scripts = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
    let mission = std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
    let make = || admit(bin.clone(), scripts.clone(), mission.clone()).unwrap();
    let mut world = DisposableWorld::new([2025, 1, 12, 8, 30]);
    for case in 0..5 {
        let mut startup = make();
        let other = make();
        let other_plan = other
            .prepare_factory_plan(FactoryLimits::default())
            .unwrap();
        startup
            .run_disposable_null_hive_once(
                &mut world,
                MissionPrepareLimits::default(),
                MissionLimits::default(),
            )
            .unwrap();
        let snapshot = world.snapshot();
        let mut escaped_handle = None;
        {
            let scope = startup
                .begin_disposable_initializers_once(&mut world)
                .unwrap();
            let plan = scope.prepare_plan(FactoryLimits::default()).unwrap();
            let caller = scope
                .run_with_caller(
                    &plan,
                    ScopedCallerPolicy::SelectedInitializersThenIsolatedCaller,
                    InitializerLimits {
                        max_objects: 7,
                        fail_before_step: None,
                    },
                    1,
                )
                .unwrap();
            let partial = caller
                .with_partial_plugins(
                    Policy::FreshIsolatedPartial,
                    Limits {
                        max_steps: 3,
                        fail_before_step: None,
                    },
                )
                .unwrap();
            let mut catalog =
                SourceCatalog::new(if case == 3 { &other_plan } else { &plan }).unwrap();
            let mut attempt = partial.register_sequence(
                CompileProfile {
                    no_gui: true,
                    diag_developer: false,
                },
                RoleFacts {
                    multiplayer: case != 2,
                    client: false,
                    server: true,
                    debug: case == 2,
                },
                &mut catalog,
                SequenceLimits {
                    max_calls: 64,
                    max_entries: if case == 1 { 2 } else { 64 },
                    max_scan_bytes: 1024 * 1024 * 1024,
                },
            );
            drop(catalog);
            let manager = attempt.state().partial_manager();
            assert_eq!(manager.plugin_count(), 0);
            assert!(attempt.state().caller().caller_is_private_global());
            match case {
                0 | 4 => {
                    assert_eq!(attempt.outcome().as_ref().unwrap().registered, 11);
                    assert_eq!(manager.registered_count(), 11);
                    for i in 0..11 {
                        let ty = manager.registered_type(i).unwrap();
                        assert!(ty.source_declaration().is_some());
                        assert!(ty.source_chain().len() >= 2);
                    }
                }
                1 => {
                    assert_eq!(
                        attempt.outcome().as_ref().unwrap_err().kind,
                        SequenceErrorKind::Capacity
                    );
                    assert_eq!(manager.registered_count(), 2);
                }
                2 => {
                    assert_eq!(
                        attempt.outcome().as_ref().unwrap_err().kind,
                        SequenceErrorKind::ConditionalDeclaration
                    );
                    let duplicates: Vec<_> = (0..manager.registered_count())
                        .filter_map(|i| manager.registered_type(i))
                        .filter(|t| t.name() == "PluginConfigEmotesProfile")
                        .collect();
                    assert_eq!(duplicates.len(), 2);
                    assert!(duplicates[0].same_type(duplicates[1]));
                }
                3 => {
                    assert_eq!(
                        attempt.outcome().as_ref().unwrap_err().kind,
                        SequenceErrorKind::WrongSource
                    );
                    assert_eq!(manager.registered_count(), 0);
                }
                _ => unreachable!(),
            }
            if case == 0 || case == 4 {
                let handle = attempt
                    .insert_lifecycle(LifecyclePolicy::IsolatedEmptyManager)
                    .unwrap();
                assert!(handle.is_live());
                assert_eq!(attempt.dispatch_lifecycle(&handle), Ok(()));
                assert_eq!(attempt.state().next_unsupported().range, 4686..5306);
                assert!(matches!(
                    attempt.insert_lifecycle(LifecyclePolicy::IsolatedEmptyManager),
                    Err(LifecycleError::AlreadyAttempted)
                ));
                if case == 4 {
                    attempt.remove_lifecycle(&handle).unwrap();
                    assert!(!handle.is_live());
                    assert_eq!(
                        attempt.dispatch_lifecycle(&handle),
                        Err(LifecycleError::NoCallback)
                    );
                }
                escaped_handle = Some(handle);
            } else {
                assert!(matches!(
                    attempt.insert_lifecycle(LifecyclePolicy::IsolatedEmptyManager),
                    Err(LifecycleError::SequenceIncomplete)
                ));
                assert!(matches!(
                    attempt.insert_lifecycle(LifecyclePolicy::IsolatedEmptyManager),
                    Err(LifecycleError::AlreadyAttempted)
                ));
            }
        }
        if let Some(handle) = escaped_handle {
            assert!(!handle.is_live());
        }
        let date = world.date();
        world.compare_and_apply(&snapshot, date).unwrap();
        assert_eq!(
            startup.continuation_status(),
            ContinuationStatus::UnsupportedNextStage
        );
        assert!(matches!(
            startup.begin_disposable_initializers_once(&mut world),
            Err(FactoryAdmissionError::AlreadyAttempted)
        ));
    }
}

#[test]
#[ignore = "requires pinned original inputs"]
fn first_registration_retains_catalog_type_in_the_actual_world_scope() {
    use dayz_bootstrap::ScopedCallerPolicy;
    use dayz_enforce::plugin_partial::{
        Limits, Policy, RegistrationError, RegistrationLimits, RegistrationPolicy, RoleFacts,
        TypeCatalog,
    };
    let root = PathBuf::from(std::env::var_os("DAYZ_C45_REFERENCE").expect("reference root"));
    let bin = std::fs::read(root.join("dta/bin.pbo")).unwrap();
    let scripts = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
    let mission = std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
    let mut world = DisposableWorld::new([2025, 1, 12, 8, 30]);
    for case in 0..4 {
        let mut startup = admit(bin.clone(), scripts.clone(), mission.clone()).unwrap();
        startup
            .run_disposable_null_hive_once(
                &mut world,
                MissionPrepareLimits::default(),
                MissionLimits::default(),
            )
            .unwrap();
        let snapshot = world.snapshot();
        {
            let scope = startup
                .begin_disposable_initializers_once(&mut world)
                .unwrap();
            let plan = scope.prepare_plan(FactoryLimits::default()).unwrap();
            let caller = scope
                .run_with_caller(
                    &plan,
                    ScopedCallerPolicy::SelectedInitializersThenIsolatedCaller,
                    InitializerLimits {
                        max_objects: 7,
                        fail_before_step: None,
                    },
                    1,
                )
                .unwrap();
            let partial = caller
                .with_partial_plugins(
                    Policy::FreshIsolatedPartial,
                    Limits {
                        max_steps: 3,
                        fail_before_step: None,
                    },
                )
                .unwrap();
            let mut catalog = TypeCatalog::new();
            if case != 1 {
                catalog.define_horticulture().unwrap();
            }
            let limit = match case {
                2 => 0,
                3 => 2,
                _ => 1,
            };
            let result = partial.register_first(
                RegistrationPolicy::PinnedFirstWithControlledCatalog,
                RoleFacts {
                    multiplayer: true,
                    client: false,
                    server: true,
                    debug: false,
                },
                &catalog,
                RegistrationLimits { max_entries: limit },
            );
            match case {
                0 => {
                    let partial = result.unwrap();
                    let ty = partial.partial_manager().registered_type(0).unwrap();
                    assert!(ty.same_type(catalog.horticulture().unwrap()));
                    assert_eq!(partial.next_unsupported().range, 1318..1374);
                    drop(catalog);
                    assert_eq!(
                        partial.partial_manager().registered_type(0).unwrap().name(),
                        "PluginHorticulture"
                    );
                    assert_eq!(partial.partial_manager().plugin_count(), 0);
                    assert!(partial.caller().caller_is_private_global());
                    assert!(matches!(
                        partial.register_first(
                            RegistrationPolicy::PinnedFirstWithControlledCatalog,
                            RoleFacts {
                                multiplayer: true,
                                client: false,
                                server: true,
                                debug: false
                            },
                            &TypeCatalog::new(),
                            RegistrationLimits { max_entries: 1 }
                        ),
                        Err(RegistrationError::AlreadyAttempted)
                    ));
                }
                1 => assert!(matches!(result, Err(RegistrationError::UnresolvedType))),
                2 => assert!(matches!(result, Err(RegistrationError::Capacity))),
                3 => assert!(matches!(result, Err(RegistrationError::InvalidLimit))),
                _ => unreachable!(),
            }
        }
        // A successful no-op compare proves no intervening revision change.
        let date = world.date();
        world.compare_and_apply(&snapshot, date).unwrap();
        assert_eq!(
            startup.continuation_status(),
            ContinuationStatus::UnsupportedNextStage
        );
        assert!(matches!(
            startup.begin_disposable_initializers_once(&mut world),
            Err(FactoryAdmissionError::AlreadyAttempted)
        ));
    }
}

#[test]
#[ignore = "requires pinned original inputs"]
fn partial_plugins_remain_bound_to_world_and_failed_attempts_are_terminal() {
    use dayz_bootstrap::ScopedCallerPolicy;
    use dayz_enforce::plugin_partial::{Error, Limits, Policy};
    let root = PathBuf::from(std::env::var_os("DAYZ_C45_REFERENCE").expect("reference root"));
    let bin = std::fs::read(root.join("dta/bin.pbo")).unwrap();
    let scripts = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
    let mission = std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
    let make = || admit(bin.clone(), scripts.clone(), mission.clone()).unwrap();
    let mut world = DisposableWorld::new([2025, 1, 12, 8, 30]);
    for failing in [None, Some(0), Some(1), Some(2)] {
        let mut startup = make();
        startup
            .run_disposable_null_hive_once(
                &mut world,
                MissionPrepareLimits::default(),
                MissionLimits::default(),
            )
            .unwrap();
        let date = world.date();
        {
            let scope = startup
                .begin_disposable_initializers_once(&mut world)
                .unwrap();
            let plan = scope.prepare_plan(FactoryLimits::default()).unwrap();
            let caller = scope
                .run_with_caller(
                    &plan,
                    ScopedCallerPolicy::SelectedInitializersThenIsolatedCaller,
                    InitializerLimits {
                        max_objects: 7,
                        fail_before_step: None,
                    },
                    1,
                )
                .unwrap();
            let result = caller.with_partial_plugins(
                Policy::FreshIsolatedPartial,
                Limits {
                    max_steps: 3,
                    fail_before_step: failing,
                },
            );
            if let Some(step) = failing {
                assert!(matches!(result, Err(Error::Injected { completed }) if completed == step));
            } else {
                let partial = result.unwrap();
                assert!(partial.caller().caller_is_private_global());
                assert_eq!(partial.partial_manager().registered_count(), 0);
                assert_eq!(partial.partial_manager().plugin_count(), 0);
                assert!(partial.partial_manager().boundary().contains("incomplete"));
            }
        }
        assert_eq!(world.date(), date);
        assert_eq!(
            startup.continuation_status(),
            ContinuationStatus::UnsupportedNextStage
        );
        assert!(matches!(
            startup.begin_disposable_initializers_once(&mut world),
            Err(FactoryAdmissionError::AlreadyAttempted)
        ));
    }
}

#[test]
#[ignore = "requires pinned original inputs"]
fn isolated_caller_composition_is_world_scoped_and_terminal() {
    use dayz_bootstrap::{ScopedCallerError, ScopedCallerPolicy, ScopedInitializerError};
    let root = PathBuf::from(std::env::var_os("DAYZ_C45_REFERENCE").expect("reference root"));
    let bin = std::fs::read(root.join("dta/bin.pbo")).unwrap();
    let scripts = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
    let mission = std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
    let make = || admit(bin.clone(), scripts.clone(), mission.clone()).unwrap();
    let start = |s: &mut dayz_bootstrap::AdmittedStartup, w: &mut DisposableWorld| {
        s.run_disposable_null_hive_once(
            w,
            MissionPrepareLimits::default(),
            MissionLimits::default(),
        )
        .unwrap();
    };
    let limits = InitializerLimits {
        max_objects: 7,
        fail_before_step: None,
    };
    let policy = ScopedCallerPolicy::SelectedInitializersThenIsolatedCaller;
    let mut world = DisposableWorld::new([2026, 9, 20, 1, 2]);
    let mut s = make();
    start(&mut s, &mut world);
    let date_before = world.date();
    {
        let scope = s.begin_disposable_initializers_once(&mut world).unwrap();
        let plan = scope.prepare_plan(FactoryLimits::default()).unwrap();
        let state = scope.run_with_caller(&plan, policy, limits, 1).unwrap();
        assert_eq!(state.policy(), policy);
        assert_eq!(state.initializers().invokers().len(), 6);
        assert_eq!(state.initializers().dummy_player_count(), 0);
        assert!(std::ptr::eq(
            state.initializers().source_plan().source(),
            plan.source()
        ));
        assert!(state.caller_is_isolated() && state.caller_is_private_global());
        assert!(state.boundary().contains("incomplete"));
        assert!(matches!(
            scope.run_with_caller(&plan, policy, limits, 1),
            Err(ScopedCallerError::Initializers(
                ScopedInitializerError::AlreadyAttempted
            ))
        ));
        drop(state);
    }
    assert_eq!(world.date(), date_before);
    assert_eq!(
        s.continuation_status(),
        ContinuationStatus::UnsupportedNextStage
    );
    assert!(matches!(
        s.begin_disposable_initializers_once(&mut world),
        Err(FactoryAdmissionError::AlreadyAttempted)
    ));
    let mut fail = make();
    start(&mut fail, &mut world);
    {
        let scope = fail.begin_disposable_initializers_once(&mut world).unwrap();
        let plan = scope.prepare_plan(FactoryLimits::default()).unwrap();
        assert!(matches!(
            scope.run_with_caller(&plan, policy, limits, 0),
            Err(ScopedCallerError::Dispatcher(_))
        ));
        assert!(matches!(
            scope.run_with_caller(&plan, policy, limits, 1),
            Err(ScopedCallerError::Initializers(
                ScopedInitializerError::AlreadyAttempted
            ))
        ));
    }
    let mut failed_init = make();
    start(&mut failed_init, &mut world);
    {
        let scope = failed_init
            .begin_disposable_initializers_once(&mut world)
            .unwrap();
        let plan = scope.prepare_plan(FactoryLimits::default()).unwrap();
        assert!(matches!(
            scope.run_with_caller(
                &plan,
                policy,
                InitializerLimits {
                    max_objects: 6,
                    fail_before_step: None
                },
                1
            ),
            Err(ScopedCallerError::Initializers(
                ScopedInitializerError::Initializers(_)
            ))
        ));
        assert!(matches!(
            scope.run_with_caller(&plan, policy, limits, 1),
            Err(ScopedCallerError::Initializers(
                ScopedInitializerError::AlreadyAttempted
            ))
        ));
    }
    let foreign_startup = make();
    let foreign_plan = foreign_startup
        .prepare_factory_plan(FactoryLimits::default())
        .unwrap();
    let mut other = make();
    start(&mut other, &mut world);
    {
        let scope = other
            .begin_disposable_initializers_once(&mut world)
            .unwrap();
        let _plan = scope.prepare_plan(FactoryLimits::default()).unwrap();
        assert!(matches!(
            scope.run_with_caller(&foreign_plan, policy, limits, 1),
            Err(ScopedCallerError::Initializers(
                ScopedInitializerError::WrongSource
            ))
        ));
    }
    assert_eq!(world.date(), date_before);
}

#[test]
#[ignore = "requires pinned original inputs"]
fn controlled_initializers_are_scoped_to_the_completed_world() {
    use dayz_bootstrap::ScopedInitializerError;
    let root = PathBuf::from(std::env::var_os("DAYZ_C45_REFERENCE").expect("reference root"));
    let bin = std::fs::read(root.join("dta/bin.pbo")).unwrap();
    let scripts = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
    let mission = std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
    let make = || admit(bin.clone(), scripts.clone(), mission.clone()).unwrap();
    let start = |startup: &mut dayz_bootstrap::AdmittedStartup, world: &mut DisposableWorld| {
        startup
            .run_disposable_null_hive_once(
                world,
                MissionPrepareLimits::default(),
                MissionLimits::default(),
            )
            .unwrap();
    };
    let limits = InitializerLimits {
        max_objects: 7,
        fail_before_step: None,
    };
    let mut world = DisposableWorld::new([2025, 1, 12, 8, 30]);
    let mut startup = make();
    start(&mut startup, &mut world);
    world.set_date([2026, 9, 20, 1, 2]);
    {
        let scope = startup
            .begin_disposable_initializers_once(&mut world)
            .unwrap();
        let plan = scope.prepare_plan(FactoryLimits::default()).unwrap();
        let state = scope
            .run(&plan, InitializerPolicy::InvokersThenDummyArray, limits)
            .unwrap();
        assert_eq!(state.initializers().invokers().len(), 6);
        assert_eq!(state.initializers().dummy_player_count(), 0);
        assert!(matches!(
            scope.run(&plan, InitializerPolicy::InvokersThenDummyArray, limits),
            Err(ScopedInitializerError::AlreadyAttempted)
        ));
        drop(state);
    }
    assert_eq!(world.date(), [2026, 9, 20, 1, 2]);
    assert_eq!(
        startup.continuation_status(),
        ContinuationStatus::UnsupportedNextStage
    );
    assert!(matches!(
        startup.begin_disposable_initializers_once(&mut world),
        Err(FactoryAdmissionError::AlreadyAttempted)
    ));
    assert!(matches!(
        startup.admit_disposable_factory_once(&world, FactoryLimits::default()),
        Err(FactoryAdmissionError::AlreadyAttempted)
    ));

    let mut early = make();
    assert!(matches!(
        early.begin_disposable_initializers_once(&mut world),
        Err(FactoryAdmissionError::MainNotBound)
    ));
    assert!(matches!(
        early.begin_disposable_initializers_once(&mut world),
        Err(FactoryAdmissionError::AlreadyAttempted)
    ));
    let mut wrong = make();
    start(&mut wrong, &mut world);
    let mut foreign = DisposableWorld::new(world.date());
    assert!(matches!(
        wrong.begin_disposable_initializers_once(&mut foreign),
        Err(FactoryAdmissionError::WrongWorld)
    ));
    assert!(matches!(
        wrong.begin_disposable_initializers_once(&mut world),
        Err(FactoryAdmissionError::AlreadyAttempted)
    ));

    for step in 0..7 {
        let mut s = make();
        start(&mut s, &mut world);
        let scope = s.begin_disposable_initializers_once(&mut world).unwrap();
        let plan = scope.prepare_plan(FactoryLimits::default()).unwrap();
        let failure = InitializerLimits {
            max_objects: 7,
            fail_before_step: Some(step),
        };
        assert!(matches!(
            scope.run(&plan, InitializerPolicy::InvokersThenDummyArray, failure),
            Err(ScopedInitializerError::Initializers(_))
        ));
        assert!(matches!(
            scope.run(&plan, InitializerPolicy::InvokersThenDummyArray, limits),
            Err(ScopedInitializerError::AlreadyAttempted)
        ));
    }

    let mut bad = make();
    start(&mut bad, &mut world);
    {
        let scope = bad.begin_disposable_initializers_once(&mut world).unwrap();
        let no_memory = FactoryLimits {
            max_tokens: 0,
            max_memory_bytes: 0,
        };
        assert!(matches!(
            scope.prepare_plan(no_memory),
            Err(ScopedInitializerError::Preparation(_))
        ));
        assert!(matches!(
            scope.prepare_plan(FactoryLimits::default()),
            Err(ScopedInitializerError::AlreadyAttempted)
        ));
    }
    assert!(matches!(
        bad.begin_disposable_initializers_once(&mut world),
        Err(FactoryAdmissionError::AlreadyAttempted)
    ));

    let other = make();
    let other_plan = other
        .prepare_factory_plan(FactoryLimits::default())
        .unwrap();
    let mut bound = make();
    start(&mut bound, &mut world);
    {
        let scope = bound
            .begin_disposable_initializers_once(&mut world)
            .unwrap();
        let _plan = scope.prepare_plan(FactoryLimits::default()).unwrap();
        assert!(matches!(
            scope.run(
                &other_plan,
                InitializerPolicy::InvokersThenDummyArray,
                limits
            ),
            Err(ScopedInitializerError::WrongSource)
        ));
        assert!(matches!(
            scope.run(
                &other_plan,
                InitializerPolicy::InvokersThenDummyArray,
                limits
            ),
            Err(ScopedInitializerError::AlreadyAttempted)
        ));
    }

    let mut dropped = make();
    start(&mut dropped, &mut world);
    {
        let _scope = dropped
            .begin_disposable_initializers_once(&mut world)
            .unwrap();
    }
    assert!(matches!(
        dropped.begin_disposable_initializers_once(&mut world),
        Err(FactoryAdmissionError::AlreadyAttempted)
    ));
}

#[test]
#[ignore = "requires pinned original inputs"]
fn factory_admission_is_one_attempt_bound_to_completed_world() {
    let root = PathBuf::from(std::env::var_os("DAYZ_C45_REFERENCE").expect("reference root"));
    let bin = std::fs::read(root.join("dta/bin.pbo")).unwrap();
    let scripts = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
    let mission = std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
    let mut startup = admit(bin.clone(), scripts.clone(), mission.clone()).unwrap();
    let mut world = DisposableWorld::new([2025, 1, 12, 8, 30]);
    startup
        .run_disposable_null_hive_once(
            &mut world,
            MissionPrepareLimits::default(),
            MissionLimits::default(),
        )
        .unwrap();
    world.set_date([2026, 9, 20, 1, 2]); // same-owner revisions are allowed
    assert_eq!(
        startup
            .admit_disposable_factory_once(&world, FactoryLimits::default())
            .unwrap(),
        FactoryAdmissionOutcome::UnsupportedConstruction
    );
    assert!(matches!(
        startup.admit_disposable_factory_once(&world, FactoryLimits::default()),
        Err(FactoryAdmissionError::AlreadyAttempted)
    ));
    assert_eq!(world.date(), [2026, 9, 20, 1, 2]);
    assert_eq!(
        startup.continuation_status(),
        ContinuationStatus::UnsupportedNextStage
    );

    let mut wrong = admit(bin.clone(), scripts.clone(), mission.clone()).unwrap();
    wrong
        .run_disposable_null_hive_once(
            &mut world,
            MissionPrepareLimits::default(),
            MissionLimits::default(),
        )
        .unwrap();
    let foreign = DisposableWorld::new(world.date());
    assert!(matches!(
        wrong.admit_disposable_factory_once(&foreign, FactoryLimits::default()),
        Err(FactoryAdmissionError::WrongWorld)
    ));
    assert!(matches!(
        wrong.admit_disposable_factory_once(&world, FactoryLimits::default()),
        Err(FactoryAdmissionError::AlreadyAttempted)
    ));

    let mut early = admit(bin.clone(), scripts.clone(), mission.clone()).unwrap();
    assert!(matches!(
        early.admit_disposable_factory_once(&world, FactoryLimits::default()),
        Err(FactoryAdmissionError::MainNotBound)
    ));
    assert!(matches!(
        early.admit_disposable_factory_once(&world, FactoryLimits::default()),
        Err(FactoryAdmissionError::AlreadyAttempted)
    ));

    let mut bad = admit(bin, scripts, mission).unwrap();
    bad.run_disposable_null_hive_once(
        &mut world,
        MissionPrepareLimits::default(),
        MissionLimits::default(),
    )
    .unwrap();
    assert!(matches!(
        bad.admit_disposable_factory_once(
            &world,
            FactoryLimits {
                max_tokens: 0,
                ..FactoryLimits::default()
            }
        ),
        Err(FactoryAdmissionError::Preparation(_))
    ));
    assert!(matches!(
        bad.admit_disposable_factory_once(&world, FactoryLimits::default()),
        Err(FactoryAdmissionError::AlreadyAttempted)
    ));
}

#[test]
#[ignore = "requires pinned original inputs"]
fn disposable_world_is_updated_only_by_completed_null_hive_attempt() {
    let root = PathBuf::from(std::env::var_os("DAYZ_C45_REFERENCE").expect("reference root"));
    let bin = std::fs::read(root.join("dta/bin.pbo")).unwrap();
    let scripts = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
    let mission = std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
    let mut startup = admit(bin.clone(), scripts.clone(), mission.clone()).unwrap();
    let mut world = DisposableWorld::new([2025, 1, 12, 8, 30]);
    let other = DisposableWorld::new([2000, 9, 22, 1, 2]);
    let result = startup
        .run_disposable_null_hive_once(
            &mut world,
            MissionPrepareLimits::default(),
            MissionLimits::default(),
        )
        .unwrap();
    assert!(result.date_applied);
    assert_eq!(world.date(), [2025, 9, 20, 8, 30]);
    assert_eq!(other.date(), [2000, 9, 22, 1, 2]);
    assert_eq!(
        startup.continuation_status(),
        ContinuationStatus::UnsupportedNextStage
    );
    assert!(
        startup
            .run_disposable_null_hive_once(
                &mut world,
                MissionPrepareLimits::default(),
                MissionLimits::default()
            )
            .is_err()
    );
    assert_eq!(world.date(), [2025, 9, 20, 8, 30]);

    let mut no_write = admit(bin.clone(), scripts.clone(), mission.clone()).unwrap();
    let mut untouched = DisposableWorld::new([2025, 9, 22, 8, 30]);
    let result = no_write
        .run_disposable_null_hive_once(
            &mut untouched,
            MissionPrepareLimits::default(),
            MissionLimits::default(),
        )
        .unwrap();
    assert!(!result.date_applied);
    assert_eq!(untouched.date(), [2025, 9, 22, 8, 30]);

    let mut failed = admit(bin, scripts, mission).unwrap();
    let mut failed_world = DisposableWorld::new([2025, 1, 12, 8, 30]);
    let limits = MissionLimits {
        max_steps: 0,
        ..MissionLimits::default()
    };
    let result = failed
        .run_disposable_null_hive_once(&mut failed_world, MissionPrepareLimits::default(), limits)
        .unwrap();
    assert!(!result.date_applied);
    assert_eq!(failed_world.date(), [2025, 1, 12, 8, 30]);
    assert_eq!(failed.state(), SessionState::AttemptFailed);
}

#[test]
#[ignore = "requires pinned original inputs"]
fn factory_admission_retains_source_and_does_not_advance_startup() {
    let root = PathBuf::from(std::env::var_os("DAYZ_C45_REFERENCE").expect("reference root"));
    let session = admit(
        std::fs::read(root.join("dta/bin.pbo")).unwrap(),
        std::fs::read(root.join("dta/scripts.pbo")).unwrap(),
        std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap(),
    )
    .unwrap();
    let plan = session
        .prepare_factory_plan(FactoryLimits::default())
        .unwrap();
    let setter = session.prepare_dispatcher_plan().unwrap();
    assert!(
        setter
            .shared_package()
            .shares_storage_with(plan.source().shared_package())
    );
    let mut controlled = DispatcherSession::new(1).unwrap();
    let reference = controlled.create().unwrap();
    setter.execute(&mut controlled, Some(&reference)).unwrap();
    assert!(controlled.global().unwrap().same_object(&reference));
    setter.execute(&mut controlled, None).unwrap();
    assert!(controlled.global().is_none());
    drop(reference);
    let caller_plan = session
        .prepare_caller_creation(CallerProfile::IsolatedPinnedDeclarations)
        .unwrap();
    let caller = caller_plan.execute(&mut controlled).unwrap();
    assert!(caller.is_isolated_pinned_caller());
    assert!(controlled.global().unwrap().same_object(&caller));
    assert!(caller_plan.execute(&mut controlled).is_err());
    assert!(controlled.global().unwrap().same_object(&caller));
    assert_eq!(
        plan.boundary(),
        ConstructionBoundary::UnsupportedConstruction
    );
    assert_eq!(plan.provenance().callable.range, 2712..2788);
    assert_eq!(plan.class_chain().len(), 5);
    assert_eq!(session.state(), SessionState::Admitted);
    assert_eq!(
        session.continuation_status(),
        ContinuationStatus::MainNotCompleted
    );
    assert!(
        session
            .prepare_factory_plan(FactoryLimits {
                max_tokens: 0,
                ..FactoryLimits::default()
            })
            .is_err()
    );
    assert_eq!(session.state(), SessionState::Admitted);
}

fn date(v: &serde_json::Value) -> MissionDate {
    let get = |n: usize| v[n].as_i64().unwrap().try_into().unwrap();
    MissionDate {
        year: get(0),
        month: get(1),
        day: get(2),
        hour: get(3),
        minute: get(4),
    }
}
fn fault(v: &serde_json::Value) -> Option<MissionHostOperation> {
    match v.as_str() {
        None => None,
        Some("CreateHive") => Some(MissionHostOperation::CreateHive),
        Some("InitOffline") => Some(MissionHostOperation::InitOffline),
        Some("GetDate") => Some(MissionHostOperation::GetDate),
        Some("SetDate") => Some(MissionHostOperation::SetDate),
        _ => panic!("unsupported oracle fault"),
    }
}

#[test]
#[ignore = "requires pinned original inputs and independently sealed C21 oracle"]
fn original_oracle_sessions_and_one_attempt_failures() {
    let root = PathBuf::from(std::env::var_os("DAYZ_C45_REFERENCE").expect("reference root"));
    let oracle_path = PathBuf::from(std::env::var_os("DAYZ_C48_ORACLE").expect("oracle path"));
    let oracle_bytes = std::fs::read(oracle_path).unwrap();
    assert_eq!(
        format!("{:x}", Sha256::digest(&oracle_bytes)),
        "eb7c070e2c76ce379c001dec04e5f4b4d6f8b64cd910890fc7ac2efa45bc093e"
    );
    let oracle: serde_json::Value = serde_json::from_slice(&oracle_bytes).unwrap();
    let bin = std::fs::read(root.join("dta/bin.pbo")).unwrap();
    let scripts = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
    let mission = std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
    let cases = oracle["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 12);
    for case in cases {
        let mut session = admit(bin.clone(), scripts.clone(), mission.clone()).unwrap();
        assert!(session.ownership_is_consistent());
        assert_eq!(session.state(), SessionState::Admitted);
        let mut host = ControlledMissionHost::new(
            date(&case["initial_date"]),
            case["hive_available"].as_bool().unwrap(),
        )
        .with_fault_before(fault(&case["fault_before_effect"]));
        let before = host.snapshot();
        assert_eq!(before.date, date(&case["initial_date"]));
        let result = session
            .run_main_once(
                &mut host,
                MissionPrepareLimits::default(),
                MissionLimits::default(),
            )
            .unwrap();
        let committed = case["committed"].as_bool().unwrap();
        assert_eq!(result.committed, committed, "{}", case["id"]);
        let nodes = oracle["node_annotation"]["nodes"].as_array().unwrap();
        let visits: Vec<_> = result
            .trace
            .iter()
            .filter_map(|event| {
                if let MissionTraceEvent::SourceVisit { span, step, .. } = event {
                    let unit = match span.origin {
                        MissionOrigin::MissionFile => "mission".to_owned(),
                        MissionOrigin::PackageMember(i) => format!("pbo:{i}"),
                    };
                    let node = nodes
                        .iter()
                        .find(|node| {
                            node["unit"] == unit
                                && node["span"]
                                    == serde_json::json!([span.range.start, span.range.end])
                        })
                        .expect("source visit mapped to oracle span");
                    Some((node["id"].clone(), *step))
                } else {
                    None
                }
            })
            .collect();
        let expected_visits: Vec<_> = case["source_visits"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .map(|(i, id)| (id.clone(), i + 1))
            .collect();
        assert_eq!(visits, expected_visits, "{}", case["id"]);
        let expected_caller = &case["expected_caller_host"];
        assert_eq!(result.caller.date, date(&expected_caller["date"]));
        assert_eq!(
            result.caller.init_offline_count,
            expected_caller["init_offline_count"].as_u64().unwrap() as u32
        );
        assert_eq!(result.caller, host.snapshot());
        // C21 has no separate working snapshot: independently derive its two fields
        // from the initial host and the oracle's successful effect-bearing calls.
        let mut working_date = date(&case["initial_date"]);
        let mut working_init = 0u32;
        for call in case["host_calls"].as_array().unwrap() {
            if !call["result"].is_null() {
                match call["operation"].as_str().unwrap() {
                    "InitOffline" => working_init += 1,
                    "SetDate" => working_date = date(&call["args"]),
                    _ => {}
                }
            }
        }
        assert_eq!(result.working.date, working_date, "{}", case["id"]);
        assert_eq!(
            result.working.init_offline_count, working_init,
            "{}",
            case["id"]
        );
        assert_eq!(
            session.continuation_status(),
            if committed {
                ContinuationStatus::UnsupportedNextStage
            } else {
                ContinuationStatus::MainNotCompleted
            }
        );
        assert_eq!(
            session.unsupported_next_stages(),
            &session.admission_report().unsupported_stages
        );
        assert_eq!(
            session.unsupported_next_stages(),
            &[
                "addon discovery",
                "VFS and mount precedence",
                "config inheritance and merge",
                "complete module loading",
                "native hosts and mission execution",
                "world and economy startup",
                "network and client acceptance",
            ]
        );
        assert_eq!(
            result.steps,
            case["source_steps"].as_u64().unwrap() as usize
        );
        assert_eq!(
            host.snapshot().date,
            date(&case["expected_caller_host"]["date"])
        );
        assert_eq!(
            host.snapshot().init_offline_count,
            case["expected_caller_host"]["init_offline_count"]
                .as_u64()
                .unwrap() as u32
        );
        let calls: Vec<_> = result
            .trace
            .iter()
            .filter_map(|event| match event {
                MissionTraceEvent::HostCall {
                    operation,
                    after_step,
                    ..
                } => Some((serde_json::to_value(operation).unwrap(), *after_step)),
                _ => None,
            })
            .collect();
        let expected: Vec<_> = case["host_calls"]
            .as_array()
            .unwrap()
            .iter()
            .map(|call| {
                (
                    call["operation"].clone(),
                    call["after_source_step"].as_u64().unwrap() as usize,
                )
            })
            .collect();
        assert_eq!(calls, expected, "{}", case["id"]);
        assert_eq!(
            session.state(),
            if committed {
                SessionState::ControlledMainCompleted
            } else {
                SessionState::AttemptFailed
            }
        );
        assert_eq!(
            result.status,
            if committed {
                MissionExecutionStatus::Completed
            } else {
                MissionExecutionStatus::Failed
            }
        );
        let after = host.snapshot();
        assert!(matches!(
            session.run_main_once(
                &mut host,
                MissionPrepareLimits::default(),
                MissionLimits::default()
            ),
            Err(AttemptError::AlreadyAttempted)
        ));
        assert_eq!(host.snapshot(), after);
    }
    let mut first = admit(bin.clone(), scripts.clone(), mission.clone()).unwrap();
    let second = admit(bin.clone(), scripts.clone(), mission.clone()).unwrap();
    assert_eq!(
        serde_json::to_value(first.admission_report()).unwrap(),
        serde_json::to_value(preflight(bin.clone(), scripts.clone(), mission.clone()).unwrap())
            .unwrap()
    );
    let mut host = ControlledMissionHost::new(
        MissionDate {
            year: 2026,
            month: 9,
            day: 19,
            hour: 1,
            minute: 2,
        },
        true,
    );
    let prior = host.snapshot();
    let limits = MissionPrepareLimits {
        max_nodes: 0,
        ..MissionPrepareLimits::default()
    };
    assert!(matches!(
        first.run_main_once(&mut host, limits, MissionLimits::default()),
        Err(AttemptError::Preparation(_))
    ));
    assert_eq!(first.state(), SessionState::AttemptFailed);
    assert_eq!(
        first.continuation_status(),
        ContinuationStatus::MainNotCompleted
    );
    assert_eq!(second.state(), SessionState::Admitted);
    assert_eq!(host.snapshot(), prior);
    assert!(matches!(
        first.run_main_once(
            &mut host,
            MissionPrepareLimits::default(),
            MissionLimits::default()
        ),
        Err(AttemptError::AlreadyAttempted)
    ));
    let mut third = admit(bin, scripts, mission).unwrap();
    let run_limits = MissionLimits {
        max_steps: 0,
        ..MissionLimits::default()
    };
    let failed = third
        .run_main_once(&mut host, MissionPrepareLimits::default(), run_limits)
        .unwrap();
    assert_eq!(failed.status, MissionExecutionStatus::Failed);
    assert_eq!(failed.working, prior);
    assert_eq!(failed.caller, prior);
    assert!(matches!(
        third.run_main_once(
            &mut host,
            MissionPrepareLimits::default(),
            MissionLimits::default()
        ),
        Err(AttemptError::AlreadyAttempted)
    ));
    assert_eq!(host.snapshot(), prior);
    assert_eq!(third.state(), SessionState::AttemptFailed);
    assert_eq!(host.snapshot(), prior);
}
