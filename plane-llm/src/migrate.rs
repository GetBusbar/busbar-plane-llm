// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE PLANE'S 1.5.5 UPGRADE (the boot's migration, WBS r11 (c)): there is nothing for the plane to convert.
//! It answers no credential need (the credential of a `jwt-bearer` provider is converted by the auth plugin
//! that owns it, through core's binding, never named by the plane), no destination need (the provider hosts
//! are core's, its candidate walk), and reads neither `providers` nor `SOURCE_DOCUMENTS`.

use busbar_contract::abi::sdk::migrate::{Migrate, Migrated};
use serde_json::Value;

/// The plane's migration: the settings, unchanged, with no report and no need.
#[derive(Debug)]
pub struct LlmMigration;

impl Migrate for LlmMigration {
    type Kind = busbar_contract::plugin::markers::PlaneKind;
    fn migrate_references(settings: Value, _from: &str) -> Migrated {
        Migrated::new(settings, Vec::new(), Vec::new())
    }
    fn migrate(settings: Value, _from: &str) -> Migrated {
        Migrated::new(settings, Vec::new(), Vec::new())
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
mod no_credential_need_tests {
    use super::*;
    use serde_json::json;

    /// WBS r11 (c): `migrate` names no other plugin. The `jwt-bearer` provider's credential is
    /// converted by the auth plugin that owns it (core's binding), never asked for by the plane, so
    /// the plane answers no need on any 1.5.5 provider shape, reads no `SOURCE_DOCUMENTS`, and
    /// returns the settings as they came.
    #[test]
    fn migrate_raises_no_credential_need_on_a_jwt_bearer_provider() {
        let fixtures = [
            json!({"providers": {"jwt": {"auth": "jwt-bearer", "api_key": {"env": "K"}}}}),
            json!({"providers": {"p": {"api_key": {"env": "K"}}},
                   busbar_contract::abi::sdk::migrate::SOURCE_DOCUMENTS: {"providers": {
                       "authored": {"p": {"api_key": {"env": "K"}}}, "catalog": null}}}),
        ];
        for settings in fixtures {
            let answer = LlmMigration::migrate(settings.clone(), "1.5.5");
            assert!(
                answer.needs.is_empty(),
                "plane raised a need: {:?}",
                answer.needs
            );
            assert_eq!(settings_of(&answer), settings);
            let needs = LlmMigration::migrate_references(settings, "1.5.5").needs;
            assert!(needs.is_empty(), "plane raised a need: {needs:?}");
        }
    }
}

#[cfg(test)]
mod no_destination_tests {
    use super::*;
    use busbar_contract::abi::sdk::migrate::{MigrateNeed, SOURCE_DOCUMENTS};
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
                    "used": {"base_url": "http://\x3110.20.0.1:8000", "token_url": "http://\x3110.20.0.9/t"},
                    "authored": {"base_url": "http://\x3110.20.0.2"},
                    "catalog-only": {"base_url": "http://\x3110.20.0.3", "token_url": "http://\x3110.20.0.4/t"}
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
