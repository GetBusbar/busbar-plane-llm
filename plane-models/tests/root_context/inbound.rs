// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

#[path = "refusals.rs"]
mod recorded_refusals;

fn captured_plane(
    plugins: &busbar_kernel::config::PluginsCfg,
) -> busbar_plugin_loader::adapters::plane::PlaneDescribe {
    use busbar_plugin_sdk::records::{Records, Reply, Writer as _};

    let described = crate::root::min3_boot::fixture::described(plugins, "busbar-plane-models")
        .expect("the actual admitted LLM image declares its vocabulary");
    let mut frame = Reply::new();
    for (tag, body) in &described.items {
        frame
            .put(*tag, body)
            .expect("the actual described records fit");
    }
    busbar_plugin_loader::adapters::plane::decode_describe(
        Records::new(frame.as_bytes()),
        described.methods,
        described.facts,
    )
    .expect("the production decoder reads the actual LLM declaration")
}

/// The LLM plane's four token classes (its own `codec::ir::open_class::TOKEN_CLASSES`):
/// priced through the card's token fields, every other declared class through `units`.
const LLM_TOKEN_CLASSES: [&str; 4] = ["input", "output", "cache_read", "cache_write"];

fn captured_rates(
    plane: &busbar_plugin_loader::adapters::plane::PlaneDescribe,
) -> std::collections::BTreeMap<String, busbar_kernel::config::RateEntryCfg> {
    let mut entry = busbar_kernel::config::RateEntryCfg {
        input_utok: 1.0,
        ..Default::default()
    };
    let free = json::from_value(&json::json!(0)).expect("an exact explicit free unit price");
    assert!(
        !plane.usage_classes.is_empty(),
        "the admitted LLM declares usage"
    );
    for class in &plane.usage_classes {
        if !LLM_TOKEN_CLASSES.contains(&class.class.as_ref()) {
            entry.units.insert(class.class.to_string(), free);
        }
    }
    std::collections::BTreeMap::from([("priced-context".into(), entry)])
}

fn captured_billing(
    app: &Arc<busbar_kernel::state::App>,
    book: &crate::root::durability::NodeBook,
) -> (
    Arc<crate::root::plane_node::NodeEndPost>,
    busbar_kernel::plane_driver::port_billing::PortBilling,
) {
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
    (post, billing)
}

async fn captured_native_plane(
    app: &Arc<busbar_kernel::state::App>,
    config: &busbar_kernel::config::RootCfg,
    serving: &crate::root::min3_boot::fixture::ServingFixture,
) -> crate::root::min3_boot::fixture::PlaneFixture {
    let core = app
        .governance
        .as_ref()
        .expect("the admitted application Store owns governance")
        .core_store_handle()
        .expect("the App retains its one admitted Store");
    let services =
        crate::root::serve::compose(crate::root::connector::dest_judge(config), app, core, &[]);
    serving
        .plane(
            config,
            "models",
            app,
            services
                .kernel()
                .expect("the actual root services are complete"),
        )
        .await
        .expect("the native LLM opens over the App's exact Store and secret prefix")
}

/// Actual native HTTP publication for proofs that do not exercise physical transport framing.
/// The owning root fixture retains the same admitted plane, routes and refusal callback.
async fn actual_http_plane(
    app: Arc<busbar_kernel::state::App>,
    config: &busbar_kernel::config::RootCfg,
    book: &crate::root::durability::NodeBook,
    serving: &crate::root::min3_boot::fixture::ServingFixture,
) -> crate::root::min3_boot::fixture::PublishedFixture {
    let (post, billing) = captured_billing(&app, book);
    captured_native_plane(&app, config, serving)
        .await
        .publish(app, post, billing, 32 * 1024 * 1024)
        .expect("the actual root publishes native HTTP routes before starting workers")
}

async fn actual_listener_with_routers(
    app: Arc<busbar_kernel::state::App>,
    config: &busbar_kernel::config::RootCfg,
    book: &crate::root::durability::NodeBook,
    with_llm: bool,
    serving: Option<&crate::root::min3_boot::fixture::ServingFixture>,
) -> (kin::Listener, axum::Router, axum::Router) {
    use crate::root::serve::{ListenerPlan, Served};

    let (post, billing) = captured_billing(&app, book);
    let (served, workers) = if with_llm {
        captured_native_plane(
            &app,
            config,
            serving.expect("native LLM serving retains the original admission owner"),
        )
        .await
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

/// Adopted route disposition: only actual declarations claim paths. Named/ad-hoc
/// Anthropic patterns remain positive cases; arbitrary OpenAI suffixes do not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn actual_http_routes_claim_declared_paths_and_reject_unknown_prefixes() {
    use tower::ServiceExt as _;

    // Declaration and unknown-path routing need no configured upstream. The real
    // native fixture opens the admitted plane with its default settings below.
    let (app, config, book, serving) = app(false).await;
    let published = actual_http_plane(
        app,
        &config,
        &book,
        serving.as_ref().expect("the original native serving owner"),
    )
    .await;
    for (path, pattern) in [
        ("/v1/messages", "/v1/messages"),
        ("/v1/chat/completions", "/v1/chat/completions"),
        ("/priced-context/v1/messages", "/{name}/v1/messages"),
        ("/wire/m0/v1/messages", "/{name}/{model}/v1/messages"),
    ] {
        let line = match published.guests.matched("POST", path, &[]) {
            Matched::Line(line) => line,
            _ => panic!("the actual native declaration must claim {path}"),
        };
        assert!(matches!(
            &line.claimant,
            busbar_kernel::guest::Claimant::Plane(owner) if owner == "models"
        ));
        assert_eq!(line.route.path, pattern, "{path}: the exact declared owner");
    }
    for (path, fields) in [
        ("/definitely/unknown", Vec::new()),
        ("/x/v1/chat/completions", Vec::new()),
        (
            "/whatever",
            vec![("anthropic-version", b"2023-06-01".as_slice())],
        ),
    ] {
        assert!(
            matches!(
                published.guests.matched("POST", path, &fields),
                Matched::NoRoute
            ),
            "{path}: neither suffix nor headers may invent an LLM claim"
        );
        let mut request = axum::http::Request::builder().method("POST").uri(path);
        for (name, value) in fields {
            request = request.header(name, value);
        }
        let response = published
            .data
            .clone()
            .oneshot(request.body(axum::body::Body::empty()).expect("request"))
            .await
            .expect("the actual root router answers the unknown path");
        assert_eq!(
            response.status(),
            axum::http::StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    published.stop().await.expect("native workers settle");
}

/// The native HTTP publication exercises the same claimant/route/dialect assertions
/// as the physical-listener proof, without depending on a transport framer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn actual_http_refusal_uses_only_its_sealed_claimant_route_and_dialect() {
    let (app, config, book, serving) = app(false).await;
    let published = actual_http_plane(
        app,
        &config,
        &book,
        serving.as_ref().expect("the original native serving owner"),
    )
    .await;
    let (name, head, _) = crosscut("wrong-method")
        .into_iter()
        .find(|(_, head, credentialed)| head.target == "/v1/messages" && *credentialed)
        .expect("the actual dialect has a retained method-miss golden");
    let selected = selected_line(&published.guests, &head);
    let line = &published.guests.lines()[selected as usize];
    let renderer = published
        .refuse_by_path
        .as_ref()
        .expect("the actual publication retains its sealed native renderer");
    let render = |selected_line| {
        renderer(&busbar_kernel::plane_routes::KernelRefusal {
            reason: busbar_contract::caps::ReasonCode::MethodNotAllowed,
            status: 405,
            text: "method not allowed for this resource",
            path: &head.target,
            target: &head.target,
            selected_line: Some(selected_line),
        })
    };
    let actual = kin::Refusal::of(render(line).expect("the actual sealed claimant renders"));
    assert!(differences(&actual, &name).is_empty());
    let mut foreign = line.clone();
    foreign.claimant = busbar_kernel::guest::Claimant::Plane("unpublished-foreign-plane".into());
    assert!(
        render(&foreign).is_none(),
        "a foreign claimant cannot borrow the actual image"
    );
    let mut foreign_route = line.clone();
    foreign_route.route.rung = foreign_route.route.rung.wrapping_add(1);
    assert!(
        render(&foreign_route).is_none(),
        "an unsealed route rung cannot select another operation"
    );
    let mut caller_dialect = line.clone();
    caller_dialect.dialect = caller_dialect.dialect.wrapping_add(1);
    let sealed = kin::Refusal::of(
        render(&caller_dialect).expect("the sealed actual route remains selected"),
    );
    assert!(
        differences(&sealed, &name).is_empty(),
        "the renderer uses its sealed native route instead of caller-supplied dialect metadata"
    );
    published.stop().await.expect("native workers settle");
}
