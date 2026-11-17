// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

#[path = "refusals.rs"]
mod recorded_refusals;

async fn actual_listener_with_routers(
    app: Arc<busbar_kernel::state::App>,
    config: &busbar_kernel::config::RootCfg,
    book: &crate::root::durability::NodeBook,
    with_llm: bool,
    serving: Option<&crate::root::min3_boot::fixture::ServingFixture>,
) -> (kin::Listener, axum::Router, axum::Router) {
    use crate::root::serve::{ListenerPlan, Served};
    use busbar_kernel::plane_driver::port_billing::PortBilling;
    use busbar_kernel::plane_driver::{CoreAudit, EndPost, HookJournal, PlaneMoney};

    let governance = app
        .governance
        .as_ref()
        .expect("the admitted application Store owns governance")
        .clone();
    let node = Arc::new(crate::root::plane_node::Node::new());
    node.bind_book(Arc::clone(&book.durability));
    let keys = node.kernel_and_keys().1;
    let post = Arc::new(crate::root::plane_node::NodeEndPost::new(node));
    let billing = PortBilling::new(
        Arc::new(PlaneMoney::new(
            Arc::clone(&governance),
            Arc::clone(&post) as Arc<dyn EndPost>,
        )),
        Arc::clone(&governance),
        keys,
        Arc::new(CoreAudit),
    )
    .with_journal(Arc::clone(&post) as Arc<dyn HookJournal>);
    let (served, workers) = if with_llm {
        let core = governance
            .core_store_handle()
            .expect("the App retains its one admitted Store");
        let services = crate::root::serve::compose(
            crate::root::connector::dest_judge(config),
            &app,
            core,
            &[],
        );
        serving
            .expect("native LLM serving retains the original admission owner")
            .plane(
                config,
                "llm",
                &app,
                services
                    .kernel()
                    .expect("the actual root services are complete"),
            )
            .await
            .expect("the native LLM opens over the App's exact Store and secret prefix")
            .served(&app, post, billing)
    } else {
        (
            Served {
                tables: app.serve_tables.clone(),
                post: Some(post),
                billing: Some(billing),
                ..Default::default()
            },
            crate::root::boot::workers::PreparedWorkers::new(),
        )
    };
    let sections = Default::default();
    let topology = crate::root::boot::configured_listener_needs(config, &sections)
        .expect("the actual configuration declares its physical listener needs");
    let connector = crate::root::connector::the().clone();
    let framer = move |scheme: &str| connector.framer_for(scheme);
    let plan = Arc::new(
        ListenerPlan::new(
            topology,
            crate::root::serve::transport_offers(crate::LINKED.transports, &[]),
            &framer,
        )
        .mount_planes(&served, &app, &[])
        .expect("the actual native claims prepare the physical listener and refusal renderer"),
    );
    let source = kin::Listener {
        guests: GuestList::default(),
        auths: Default::default(),
        body_limit: 16,
        app,
        door_refusals: Vec::new(),
        ids: Vec::new(),
        signed_ingress: Arc::new(|_, _| false),
        scope: None,
    };
    let mut listener = plan.policy("listen".into())(&source)
        .expect("the actual prepared listener retains its generation's producer");
    listener.ids = listener
        .guests
        .lines()
        .iter()
        .map(|_| auth_handle::next_ref_id(RefSpace::Line))
        .collect();
    let handle = Arc::new(busbar_kernel::state::AppHandle::new(Arc::clone(
        &source.app,
    )));
    let running = Arc::new(std::sync::OnceLock::new());
    let router_workers = Arc::clone(&running);
    let select = Arc::clone(&plan);
    let data = busbar_kernel::router::serve_listener_generations(
        Arc::clone(&handle),
        move |app| {
            let _retained = &router_workers;
            select.prepared(app, "listen")
        },
        32 * 1024 * 1024,
        0,
        false,
    );
    let admin = busbar_kernel::router::build_admin_router_on(&handle, 32 * 1024 * 1024, false);
    // The real generation has now been published. Either the data router or the retained
    // physical listener keeps its workers; no process-global fixture owner is involved.
    assert!(running.set(workers.start()).is_ok(), "workers start once");
    let scope = listener
        .scope
        .as_mut()
        .expect("the mounted generation has a scope");
    let admission = Arc::clone(&scope.admission);
    scope.admission = Arc::new(move |app, head| {
        let _retained = &running;
        admission(app, head)
    });
    (listener, data, admin)
}

/// The historical source helper asserted this claim on every construction. Keep the
/// assertion as its own proof so a route-contract failure does not mask the 65 statuses.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn actual_listener_retains_the_historical_post_root_fallback() {
    let (app, config, book, serving) = app(true).await;
    let listener = actual_listener(app, &config, &book, true, serving.as_ref()).await;
    let mounted = listener
        .guests
        .lines()
        .iter()
        .find(|line| {
            matches!(&line.claimant, busbar_kernel::guest::Claimant::Plane(owner) if owner == "llm")
                && line.route.methods & busbar_contract::abi::transport::route::METHOD_POST != 0
                && line.route.path_form != busbar_contract::abi::transport::route::PATH_EXACT
                && line.route.path == "/"
        })
        .expect("the actual native OPEN declares its historical POST root fallback");
    assert!(
        matches!(listener.guests.matched("POST", "/definitely/unknown", &[]),
            Matched::Line(line) if std::ptr::eq(line, mounted)),
        "the captured unknown path reaches the actual mounted fallback claim"
    );
}
