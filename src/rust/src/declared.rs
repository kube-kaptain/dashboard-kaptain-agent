//! What the environment declares: read from the content data the
//! environment's build leaves in the namespace.
//!
//! The record is an index and one or more parts, each a ConfigMap. The index
//! says which run this is and names the parts. The parts hold the run's
//! units, and under each unit every resource it declares. Their shapes are
//! the schemas of spec-environment-content-data-schema, at the version in
//! src/schemas/environment-content-data/version.
//!
//! The dashboard is about what runs. So of everything declared, what comes
//! out here is the workloads: each unit that declares at least one, with its
//! workloads. A unit of ConfigMaps alone is declared, and is nothing to
//! report on.

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::fmt;

/// The index ConfigMap, and the key that holds the document in it and in
/// every part.
pub const INDEX_NAME: &str = "kaptain-environment-content-data";
pub const KEY: &str = "content-data.yaml";

const INDEX_API: &str = "kaptain.org/environment-content-data-index/";
const PART_API: &str = "kaptain.org/environment-content-data-part/";

/// The versions of the schemas this agent reads. A record written to any
/// other is not guessed at.
const KNOWN_VERSIONS: &[&str] = &["1.1"];

/// The content data is of a version this agent was not written for. The
/// agent stops on this, so that whoever runs it sees it has fallen behind
/// the environment's build, or run ahead of it.
#[derive(Debug)]
pub struct UnknownVersion {
    pub found: String,
}

impl fmt::Display for UnknownVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the content data declares {}, and this agent reads only version {} of {}<version> and {}<version>",
            self.found,
            KNOWN_VERSIONS.join(", "),
            INDEX_API,
            PART_API
        )
    }
}

impl std::error::Error for UnknownVersion {}

/// Whether an error, anywhere in what led to it, is a version not known.
pub fn is_unknown_version(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| cause.is::<UnknownVersion>())
}

fn check_version(found: &str, wanted: &str) -> Result<()> {
    match found.strip_prefix(wanted) {
        Some(version) if KNOWN_VERSIONS.contains(&version) => Ok(()),
        _ => Err(anyhow::Error::new(UnknownVersion {
            found: found.to_string(),
        })),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Index {
    api_version: String,
    kind: String,
    name: String,
    version: String,
    parts: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Part {
    api_version: String,
    children: Vec<TopLevelUnit>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TopLevelUnit {
    name: String,
    kind: String,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    resources: Vec<Resource>,
    /// A product's units. Nothing else has any.
    #[serde(default)]
    children: Vec<ProductUnit>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProductUnit {
    name: String,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    resources: Vec<Resource>,
}

/// One declared resource. Only what the agent uses is read: the rest of what
/// the record says of a resource is left where it is.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Resource {
    kind: String,
    #[serde(default)]
    api_group: Option<String>,
    name: String,
    source_path: String,
    #[serde(default)]
    cluster_scoped: bool,
    /// What this resource makes the cluster create, where its manifest
    /// names it.
    #[serde(default)]
    creates: Vec<Created>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Created {
    kind: String,
    #[serde(default)]
    api_group: Option<String>,
    name: String,
}

/// The environment's own record, and what it declares that runs.
pub struct Declaration {
    /// environment or run-platform
    pub kind: String,
    /// The run's name, which is also the name of its one namespace.
    pub name: String,
    pub version: String,
    pub units: Vec<DeclaredUnit>,
}

pub struct DeclaredUnit {
    /// product, app, bundle, set or standalone
    pub kind: String,
    pub name: String,
    /// A product's name without the product at its start or end.
    pub short_name: Option<String>,
    /// Not there for a unit nothing gives a version to.
    pub version: Option<String>,
    pub workloads: Vec<DeclaredWorkload>,
}

pub struct DeclaredWorkload {
    pub kind: String,
    pub name: String,
    pub path: Option<String>,
    /// The app or bundle inside a product that it comes from.
    pub project: Option<String>,
    /// That project's version, which is the workload's.
    pub version: Option<String>,
}

/// The names of the parts an index lists, in order. Fails if the document
/// is not an index of a version this agent reads.
pub fn part_names(index: &str) -> Result<Vec<String>> {
    Ok(read_index(index)?.parts)
}

fn read_index(text: &str) -> Result<Index> {
    let index: Index = serde_saphyr::from_str(text).context("the content data index is not in a form the agent understands")?;
    check_version(&index.api_version, INDEX_API)?;
    if index.parts.is_empty() {
        bail!("the content data index names no parts");
    }
    Ok(index)
}

/// The kinds the dashboard reports on, each with the API group it is in. A
/// kind of the same name in another group is somebody else's, and is not one.
fn is_workload(kind: &str, api_group: Option<&str>) -> bool {
    matches!(
        (api_group.unwrap_or(""), kind),
        ("apps", "Deployment")
            | ("apps", "StatefulSet")
            | ("apps", "DaemonSet")
            | ("apps", "ReplicaSet")
            | ("batch", "Job")
            | ("batch", "CronJob")
            | ("", "Pod")
    )
}

/// A product's name always has product at its start or its end. Without it
/// the name is the product's short one. That rule is the contract: the
/// record does not carry the short name.
fn short_name_of_product(name: &str) -> Option<String> {
    name.strip_prefix("product-")
        .or_else(|| name.strip_suffix("-product"))
        .filter(|short| !short.is_empty())
        .map(str::to_string)
}

/// The workloads among some resources: the ones that are workloads
/// themselves, and the ones a resource makes the cluster create.
fn workloads_among(resources: &[Resource], project: Option<&str>, version: Option<&str>, into: &mut Vec<DeclaredWorkload>) {
    for resource in resources {
        // A cluster-scoped resource is nothing the agent can see, and no
        // workload is one.
        if resource.cluster_scoped {
            continue;
        }
        if is_workload(&resource.kind, resource.api_group.as_deref()) {
            into.push(DeclaredWorkload {
                kind: resource.kind.clone(),
                name: resource.name.clone(),
                path: Some(resource.source_path.clone()),
                project: project.map(str::to_string),
                version: version.map(str::to_string),
            });
        }
        for created in &resource.creates {
            if is_workload(&created.kind, created.api_group.as_deref()) {
                into.push(DeclaredWorkload {
                    kind: created.kind.clone(),
                    name: created.name.clone(),
                    // Declared by the manifest of what creates it.
                    path: Some(resource.source_path.clone()),
                    project: project.map(str::to_string),
                    version: version.map(str::to_string),
                });
            }
        }
    }
}

/// Read a whole record: the index, and the document of every part it names,
/// in the order it names them.
pub fn parse(index: &str, parts: &[String]) -> Result<Declaration> {
    let index = read_index(index)?;
    if parts.len() != index.parts.len() {
        bail!(
            "the content data index names {} part(s), and {} were read",
            index.parts.len(),
            parts.len()
        );
    }

    let mut units: Vec<DeclaredUnit> = Vec::new();
    for (text, name) in parts.iter().zip(&index.parts) {
        let part: Part = serde_saphyr::from_str(text)
            .with_context(|| format!("content data part {name} is not in a form the agent understands"))?;
        check_version(&part.api_version, PART_API)?;

        for unit in part.children {
            let mut workloads = Vec::new();
            // What is the unit's own. For a product, what belongs to none of
            // its units.
            workloads_among(&unit.resources, None, unit.version.as_deref(), &mut workloads);
            for inner in &unit.children {
                workloads_among(&inner.resources, Some(&inner.name), inner.version.as_deref(), &mut workloads);
            }
            if workloads.is_empty() {
                continue;
            }
            let short_name = if unit.kind == "product" {
                short_name_of_product(&unit.name)
            } else {
                None
            };
            units.push(DeclaredUnit {
                kind: unit.kind,
                name: unit.name,
                short_name,
                version: unit.version,
                workloads,
            });
        }
    }

    Ok(Declaration {
        kind: index.kind,
        name: index.name,
        version: index.version,
        units,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL_INDEX: &str = include_str!("../fixtures/content-data/full/index.yaml");
    const FULL_PART_1: &str = include_str!("../fixtures/content-data/full/part-1.yaml");
    const FULL_PART_2: &str = include_str!("../fixtures/content-data/full/part-2.yaml");

    fn full() -> Declaration {
        parse(FULL_INDEX, &[FULL_PART_1.to_string(), FULL_PART_2.to_string()]).expect("the fixtures should be readable")
    }

    fn said(workload: &DeclaredWorkload) -> String {
        format!(
            "{} {} from {} at {}",
            workload.kind,
            workload.name,
            workload.project.as_deref().unwrap_or("the unit itself"),
            workload.version.as_deref().unwrap_or("no version")
        )
    }

    #[test]
    fn the_index_says_which_run_and_names_the_parts() {
        assert_eq!(
            part_names(FULL_INDEX).unwrap(),
            vec![
                "kaptain-environment-content-data-1-x2y5z",
                "kaptain-environment-content-data-2-k7m3q"
            ]
        );
        let declaration = full();
        assert_eq!(declaration.kind, "environment");
        assert_eq!(declaration.name, "run-shop-test");
        assert_eq!(declaration.version, "1.8.0");
    }

    #[test]
    fn only_units_that_declare_something_that_runs_come_out() {
        let declaration = full();
        let units: Vec<String> = declaration
            .units
            .iter()
            .map(|unit| format!("{} {}", unit.kind, unit.name))
            .collect();
        // Not the loose ConfigMaps, and not the bundle of pull secrets.
        assert_eq!(
            units,
            vec![
                "set hand-written",
                "app mailer",
                "product shop-product",
                "standalone smoke-check.yaml"
            ]
        );
    }

    #[test]
    fn a_product_gathers_its_units_and_keeps_what_is_its_own() {
        let declaration = full();
        let product = declaration.units.iter().find(|unit| unit.kind == "product").unwrap();
        assert_eq!(product.short_name.as_deref(), Some("shop"));
        assert_eq!(product.version.as_deref(), Some("1.4.3"));
        let workloads: Vec<String> = product.workloads.iter().map(said).collect();
        assert_eq!(
            workloads,
            vec![
                "Job shop-seed from the unit itself at 1.4.3",
                "CronJob shop-report from shop-report at 1.0.7",
                "Deployment shop-web from shop-web at 2.3.1",
                "StatefulSet shop-worker from shop-worker at 1.9.0",
            ]
        );
        let web = product.workloads.iter().find(|workload| workload.name == "shop-web").unwrap();
        assert_eq!(web.path.as_deref(), Some("shop-product/shop-web/deployment.yaml"));
    }

    #[test]
    fn what_a_resource_makes_the_cluster_create_is_declared_too() {
        let declaration = full();
        let mailer = declaration.units.iter().find(|unit| unit.name == "mailer").unwrap();
        let workloads: Vec<String> = mailer.workloads.iter().map(said).collect();
        // The proxy's Deployment, by way of the EnvoyProxy that names it. Not
        // the autoscaler it also creates, which does not run anything. Not
        // the cluster-scoped binding. Not the Deployment of another group.
        assert_eq!(
            workloads,
            vec![
                "CronJob mailer-digest from the unit itself at 3.1.0",
                "Deployment mailer-proxy from the unit itself at 3.1.0",
            ]
        );
        let proxy = &mailer.workloads[1];
        assert_eq!(proxy.path.as_deref(), Some("mailer/envoyproxy.yaml"));
    }

    #[test]
    fn a_unit_nothing_gives_a_version_to_has_none() {
        let declaration = full();
        let set = declaration.units.iter().find(|unit| unit.kind == "set").unwrap();
        assert_eq!(set.version, None);
        assert_eq!(set.short_name, None);
        assert_eq!(said(&set.workloads[0]), "Deployment legacy-importer from the unit itself at no version");
        let loose = declaration.units.iter().find(|unit| unit.kind == "standalone").unwrap();
        assert_eq!(said(&loose.workloads[0]), "Pod smoke-check from the unit itself at no version");
    }

    #[test]
    fn a_product_is_short_by_losing_product_from_either_end() {
        assert_eq!(short_name_of_product("shop-product").as_deref(), Some("shop"));
        assert_eq!(short_name_of_product("product-shop").as_deref(), Some("shop"));
        assert_eq!(short_name_of_product("shop"), None);
        assert_eq!(short_name_of_product("product-"), None);
    }

    #[test]
    fn a_version_not_known_is_refused_and_said_to_be_that() {
        let newer = FULL_INDEX.replace("content-data-index/1.1", "content-data-index/2.0");
        let error = part_names(&newer).err().expect("an index of another version should be refused");
        assert!(is_unknown_version(&error));
        assert!(error.to_string().contains("environment-content-data-index/2.0"));

        let newer_part = FULL_PART_1.replace("content-data-part/1.1", "content-data-part/1.2");
        let error = parse(FULL_INDEX, &[newer_part, FULL_PART_2.to_string()])
            .err()
            .expect("a part of another version should be refused");
        assert!(is_unknown_version(&error));

        // The record this agent read before there was a schema.
        let old = "apiVersion: kaptain.org/content-data/1\nkind: environment\nname: run-shop-test\nversion: 1.8.0\nparts: [x]\n";
        assert!(is_unknown_version(&part_names(old).err().unwrap()));
    }

    #[test]
    fn a_part_where_an_index_should_be_is_refused() {
        let error = part_names(FULL_PART_1).err().expect("a part is not an index");
        assert!(!is_unknown_version(&error));
        let error = parse(FULL_INDEX, &[FULL_INDEX.to_string(), FULL_PART_2.to_string()])
            .err()
            .expect("an index is not a part");
        assert!(!is_unknown_version(&error));
    }

    #[test]
    fn every_part_named_has_to_be_there() {
        let error = parse(FULL_INDEX, &[FULL_PART_1.to_string()]).err().expect("one part of two is not the record");
        assert!(error.to_string().contains("names 2 part(s), and 1 were read"));
    }
}
