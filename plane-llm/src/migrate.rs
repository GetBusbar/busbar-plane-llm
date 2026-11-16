// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE PLANE'S 1.5.5 UPGRADE (the boot's migration): the plane's only conversion is the credential
//! needs of `jwt-bearer` providers. The provider hosts that 1.6.0 refuses unless
//! `advanced.allow_destinations` names them are core's (its candidate walk), not the plane's.

use busbar_contract::abi::sdk::migrate::{Migrate, MigrateNeed, Migrated};
use serde_json::Value;

use crate::exchange::shaping::sections;

/// The plane's migration.
#[derive(Debug)]
pub struct LlmMigration;

impl Migrate for LlmMigration {
    type Kind = busbar_contract::plugin::markers::PlaneKind;
    fn migrate_references(settings: Value, from: &str) -> Migrated {
        let mut needs = Vec::new();
        if from == "1.5.5" {
            credential_needs(&settings, &mut needs);
        }
        Migrated::new(settings, Vec::new(), needs)
    }
    fn migrate(settings: Value, from: &str) -> Migrated {
        let mut needs: Vec<MigrateNeed> = Vec::new();
        if from == "1.5.5" {
            credential_needs(&settings, &mut needs);
        }
        Migrated::new(settings, Vec::new(), needs)
    }
}

fn credential_needs(settings: &Value, needs: &mut Vec<MigrateNeed>) {
    use busbar_contract::abi::sdk::migrate::SOURCE_DOCUMENTS;
    let sources = settings
        .get(SOURCE_DOCUMENTS)
        .and_then(|s| s.get(sections::PROVIDERS));
    let authored = sources
        .and_then(|s| s.get("authored"))
        .or_else(|| settings.get(sections::PROVIDERS));
    let catalog = sources
        .and_then(|s| s.get("catalog"))
        .filter(|v| !v.is_null());
    for (name, provider) in authored.and_then(Value::as_object).into_iter().flatten() {
        let explicit = provider.get("auth").filter(|v| !v.is_null());
        let auth = explicit.or_else(|| catalog?.get(name)?.get("auth"));
        let path = vec![sections::PROVIDERS.into(), name.clone(), "api_key".into()];
        if auth.and_then(Value::as_str) == Some("jwt-bearer") {
            needs.push(MigrateNeed::MigrateCredential {
                path,
                module: "oauth".into(),
            });
        } else if sources.is_some()
            && explicit.is_none()
            && catalog.is_none()
            && provider.get("api_key").is_some()
        {
            needs.push(MigrateNeed::Review { path, reason: "supply the original providers catalog so its auth owner can check historical credential migration; the original reference was preserved".into() });
        }
    }
}

#[cfg(test)]
/// The settings a sealed [`Migrated`] carries, read back under the dev-only test kernel seal.
fn settings_of(answer: &Migrated) -> serde_json::Value {
    let seal = busbar_contract::caps::KernelSeal::acquire_for_kernel();
    serde_json::to_value(
        busbar_contract::abi::sdk::migrate::MigrationAnswer::from(answer.clone()).authoring(&seal),
    )
    .expect("migrated settings serialize")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_auth_selects_its_owner_without_lending_catalog_credentials() {
        let settings = serde_json::json!({"providers": {
            "jwt": {"auth":"jwt-bearer"}, "other": {"auth":"bearer"},
            "structured": {"auth":{"module":"oauth"}}
        }});
        let answer = LlmMigration::migrate(settings.clone(), "1.5.5");
        assert_eq!(settings_of(&answer), settings);
        assert_eq!(
            answer.needs,
            vec![MigrateNeed::MigrateCredential {
                path: vec!["providers".into(), "jwt".into(), "api_key".into()],
                module: "oauth".into()
            }]
        );
        assert!(LlmMigration::migrate(settings, "1.6.0").needs.is_empty());
    }
}

#[cfg(test)]
mod provenance_tests {
    use super::*;
    #[test]
    fn deployment_override_null_fallback_and_catalog_only_credentials_are_distinct() {
        use busbar_contract::abi::sdk::migrate::SOURCE_DOCUMENTS;
        let settings = serde_json::json!({"providers": {}, SOURCE_DOCUMENTS: {"providers": {
            "authored": {
                "inherited": {"api_key":{"env":"SOURCE"}},
                "null": {"auth":null,"api_key":{"env":"SOURCE"}},
                "override": {"auth":"bearer","api_key":{"env":"SOURCE"}},
                "structured": {"auth":{"module":"other"},"api_key":{"env":"SOURCE"}}
            },
            "catalog": {
                "inherited": {"auth":"jwt-bearer"}, "null": {"auth":"jwt-bearer"},
                "override": {"auth":"jwt-bearer"}, "structured": {"auth":"jwt-bearer"},
                "catalog-only": {"auth":"jwt-bearer","api_key":{"env":"NEVER_IMPORT"}}
            }
        }}});
        let answer = LlmMigration::migrate(settings.clone(), "1.5.5");
        assert_eq!(settings_of(&answer), settings);
        assert_eq!(answer.needs.len(), 2);
        for (need, name) in answer.needs.iter().zip(["inherited", "null"]) {
            assert_eq!(
                need,
                &MigrateNeed::MigrateCredential {
                    path: vec!["providers".into(), name.into(), "api_key".into()],
                    module: "oauth".into()
                }
            );
        }
    }
}

#[cfg(test)]
mod discovery_tests {
    use super::*;
    #[test]
    fn provider_only_discovery_converts_credentials_without_destination_changes() {
        let settings = serde_json::json!({"providers":{"old":{"auth":"jwt-bearer","base_url":"http://127.0.0.1","api_key":{"env":"SOURCE"}}}});
        let answer = LlmMigration::migrate_references(settings.clone(), "1.5.5");
        assert_eq!(settings_of(&answer), settings);
        assert!(answer.report.is_empty());
        assert_eq!(answer.needs.len(), 1);
        assert!(matches!(
            answer.needs[0],
            MigrateNeed::MigrateCredential { .. }
        ));
    }
}

#[cfg(test)]
mod no_destination_tests {
    use super::*;
    use busbar_contract::abi::sdk::migrate::SOURCE_DOCUMENTS;
    use serde_json::json;

    /// P6 (r26): the provider hosts are core's (its candidate walk and `config::allow_dest`), so
    /// `migrate` raises no destination need on the C2 (m)(2) fixtures: a private-looking provider
    /// host, a token host, and a catalog-only provider no model names.
    #[test]
    fn migrate_raises_no_destination_need_on_the_m2_fixture() {
        let fixtures = [
            json!({"providers": {"local": {"base_url": "http://ollama.internal:11434"}}}),
            json!({
                "providers": {
                    "used": {"base_url": "http://10.20.0.1:8000", "token_url": "http://10.20.0.9/t"},
                    "authored": {"base_url": "http://10.20.0.2"},
                    "catalog-only": {"base_url": "http://10.20.0.3", "token_url": "http://10.20.0.4/t"}
                },
                "models": {"m": {"provider": "used"}},
                SOURCE_DOCUMENTS: {"providers": {
                    "authored": {"authored": {}},
                    "catalog": {"used": {}, "authored": {}, "catalog-only": {}}
                }}
            }),
        ];
        for settings in fixtures {
            for from in ["1.5.5", "1.6.0"] {
                let needs = LlmMigration::migrate(settings.clone(), from).needs;
                assert!(
                    !needs
                        .iter()
                        .any(|n| matches!(n, MigrateNeed::AllowDestinationIfPrivate(_))),
                    "destination need raised from {from}: {needs:?}"
                );
            }
        }
    }
}

#[cfg(test)]
mod no_credential_need_tests {
    use super::*;
    use serde_json::json;

    /// WBS r11 (c): `migrate` names no other plugin. The `jwt-bearer` provider's credential is
    /// converted by the auth plugin that owns it (core's binding), never asked for by the plane, so
    /// the plane answers no `MigrateCredential` and no `Review` need on any 1.5.5 provider shape,
    /// and reads no `SOURCE_DOCUMENTS`.
    #[test]
    fn migrate_raises_no_credential_need_on_a_jwt_bearer_provider() {
        let fixtures = [
            json!({"providers": {"jwt": {"auth": "jwt-bearer", "api_key": {"env": "K"}}}}),
            json!({"providers": {"p": {"api_key": {"env": "K"}}},
                   busbar_contract::abi::sdk::migrate::SOURCE_DOCUMENTS: {"providers": {
                       "authored": {"p": {"api_key": {"env": "K"}}}, "catalog": null}}}),
        ];
        for settings in fixtures {
            let needs = LlmMigration::migrate(settings.clone(), "1.5.5").needs;
            assert!(needs.is_empty(), "plane raised a need: {needs:?}");
            let needs = LlmMigration::migrate_references(settings, "1.5.5").needs;
            assert!(needs.is_empty(), "plane raised a need: {needs:?}");
        }
    }
}
