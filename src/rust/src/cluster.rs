//! Everything the agent reads from its namespace, taken in one go so that a
//! report describes one moment.

use crate::declared;
use crate::kubelet::{DiskUse, Kubelets};
use crate::quantity;
use anyhow::{Context, Result};
use k8s_openapi::api::apps::v1::{DaemonSet, Deployment, ReplicaSet, StatefulSet};
use k8s_openapi::api::batch::v1::{CronJob, Job};
use k8s_openapi::api::core::v1::{ConfigMap, PersistentVolumeClaim, Pod, Service};
use k8s_openapi::api::networking::v1::NetworkPolicy;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::api::{Api, ApiResource, DynamicObject, GroupVersionKind, ListParams};
use kube::{Client, Resource};
use serde::de::DeserializeOwned;
use std::collections::BTreeMap;
use std::fmt::Debug;

/// Current use of one pod, summed over its containers.
#[derive(Clone, Copy, Default)]
pub struct Usage {
    pub cpu_millis: u64,
    pub memory_bytes: u64,
}

pub struct Cluster {
    pub deployments: Vec<Deployment>,
    pub stateful_sets: Vec<StatefulSet>,
    pub daemon_sets: Vec<DaemonSet>,
    pub replica_sets: Vec<ReplicaSet>,
    pub jobs: Vec<Job>,
    pub cron_jobs: Vec<CronJob>,
    pub pods: Vec<Pod>,
    pub services: Vec<Service>,
    pub network_policies: Vec<NetworkPolicy>,
    pub volume_claims: Vec<PersistentVolumeClaim>,
    /// By pod name. Empty where the cluster has no metrics api.
    pub usage: BTreeMap<String, Usage>,
    /// What each pod has on disk, by pod name, as its node said. A pod whose
    /// node could not be asked is not here.
    pub disk: BTreeMap<String, DiskUse>,
    /// Anything about asking the nodes that is worth saying.
    pub disk_notes: Vec<String>,
    /// The declaration's index, as the text of content-data.yaml. Not there
    /// if the namespace has none.
    pub content_index: Option<String>,
    /// The text of every part the index names, in the order it names them.
    pub content_parts: Vec<String>,
    /// Something about reading the declaration that is worth saying.
    pub declaration_note: Option<String>,
    /// The deploy state ConfigMap's data, if there is one.
    pub deploy_state: Option<BTreeMap<String, String>>,
}

async fn list<K>(client: &Client, namespace: &str) -> Result<Vec<K>>
where
    K: Resource<Scope = k8s_openapi::NamespaceResourceScope> + Clone + DeserializeOwned + Debug,
    K::DynamicType: Default,
{
    let api: Api<K> = Api::namespaced(client.clone(), namespace);
    let found = api
        .list(&ListParams::default())
        .await
        .with_context(|| format!("could not list {}", K::plural(&K::DynamicType::default())))?;
    Ok(found.items)
}

/// Whether a ReplicaSet has to be read whole. One a Deployment owns does
/// not: the report takes its name, its owner and its revision, all of which
/// are in its metadata, and says the rest of the Deployment. One nothing
/// owns is a workload itself, and its counts are in the rest of it.
fn read_whole(metadata: &ObjectMeta) -> bool {
    let owners = metadata.owner_references.as_deref().unwrap_or_default();
    let controller = owners
        .iter()
        .find(|owner| owner.controller == Some(true))
        .or_else(|| owners.first());
    !matches!(controller, Some(owner) if owner.kind == "Deployment")
}

/// Every ReplicaSet in the namespace, each with no more than the report
/// takes from it.
///
/// A Deployment keeps its old ReplicaSets, ten by default, and each holds a
/// whole pod template. Read whole they are most of what a namespace sends
/// and none of it is used. So they are listed as metadata alone, which the
/// cluster's api does itself: the rest never arrives. The few that have to
/// be read whole are then read one by one, by name.
async fn replica_sets(client: &Client, namespace: &str) -> Result<Vec<ReplicaSet>> {
    let api: Api<ReplicaSet> = Api::namespaced(client.clone(), namespace);
    let listed = api
        .list_metadata(&ListParams::default())
        .await
        .context("could not list replicasets")?;

    let mut found = Vec::new();
    for one in listed.items {
        if !read_whole(&one.metadata) {
            found.push(ReplicaSet {
                metadata: one.metadata,
                spec: None,
                status: None,
            });
            continue;
        }
        let Some(name) = one.metadata.name.as_deref() else {
            continue;
        };
        // By a list of one, so that the agent needs leave to list and no
        // more. One that has gone since it was listed gives nothing.
        let whole = api
            .list(&ListParams::default().fields(&format!("metadata.name={name}")))
            .await
            .with_context(|| format!("could not read replicaset {name}"))?;
        found.extend(whole.items);
    }
    Ok(found)
}

/// Read the namespace. A failure to read anything the report is built from
/// fails the whole read, so that a report is never quietly partial. The
/// metrics api, the nodes and the ConfigMaps are the exceptions: a cluster
/// may have no metrics, a node may not answer, and a ConfigMap that is not
/// there is itself something to say.
pub async fn read(
    client: &Client,
    namespace: &str,
    kept: &mut DeclarationKept,
    kubelets: &mut Option<Kubelets>,
) -> Result<Cluster> {
    let config_maps: Api<ConfigMap> = Api::namespaced(client.clone(), namespace);

    let (content_index, content_parts, declaration_note) = read_declaration(&config_maps, kept).await?;

    let deploy_state_name = format!("{namespace}-deploy-state");
    let deploy_state = config_maps
        .get_opt(&deploy_state_name)
        .await
        .with_context(|| format!("could not read ConfigMap {deploy_state_name}"))?
        .and_then(|config_map| config_map.data);

    // The pods first: they say which nodes to ask for disk use.
    let pods: Vec<Pod> = list(client, namespace).await?;
    let (disk, disk_notes) = match kubelets {
        Some(kubelets) => kubelets.read(&pods, namespace).await,
        None => (BTreeMap::new(), Vec::new()),
    };

    Ok(Cluster {
        deployments: list(client, namespace).await?,
        stateful_sets: list(client, namespace).await?,
        daemon_sets: list(client, namespace).await?,
        replica_sets: replica_sets(client, namespace).await?,
        jobs: list(client, namespace).await?,
        cron_jobs: list(client, namespace).await?,
        pods,
        services: list(client, namespace).await?,
        network_policies: list(client, namespace).await?,
        volume_claims: list(client, namespace).await?,
        usage: read_usage(client, namespace).await,
        disk,
        disk_notes,
        content_index,
        content_parts,
        declaration_note,
        deploy_state,
    })
}

/// What has been read of the declaration, kept from one reading of the
/// namespace to the next.
#[derive(Default)]
pub struct DeclarationKept {
    /// Each part's text, by the name of its ConfigMap. A part cannot be
    /// changed once made, and its name is made from what is in it, so a
    /// part is read once and never again.
    parts: BTreeMap<String, String>,
    /// The last index whose every part could be read, and those parts.
    whole: Option<(String, Vec<String>)>,
}

/// The document one of the declaration's ConfigMaps holds.
async fn document(config_maps: &Api<ConfigMap>, name: &str) -> Result<Option<String>> {
    Ok(config_maps
        .get_opt(name)
        .await
        .with_context(|| format!("could not read ConfigMap {name}"))?
        .and_then(|config_map| config_map.data)
        .and_then(|mut data| data.remove(declared::KEY)))
}

/// Read the index, then each part it names that has not been read before.
///
/// In the middle of a deploy the index can name a part that is not there
/// yet. The declaration last read whole stands until it is, and a note says
/// so. With nothing read whole yet, the read fails and is tried again.
async fn read_declaration(
    config_maps: &Api<ConfigMap>,
    kept: &mut DeclarationKept,
) -> Result<(Option<String>, Vec<String>, Option<String>)> {
    let Some(index) = document(config_maps, declared::INDEX_NAME).await? else {
        return Ok((None, Vec::new(), None));
    };
    let names = declared::part_names(&index)?;

    let mut parts = Vec::new();
    for name in &names {
        if let Some(text) = kept.parts.get(name) {
            parts.push(text.clone());
            continue;
        }
        match document(config_maps, name).await? {
            Some(text) => {
                kept.parts.insert(name.clone(), text.clone());
                parts.push(text);
            }
            None => {
                return match &kept.whole {
                    Some((index, parts)) => Ok((
                        Some(index.clone()),
                        parts.clone(),
                        Some(format!(
                            "the content data names part {name}, which is not there yet: going by what was declared before"
                        )),
                    )),
                    None => anyhow::bail!("the content data names part {name}, which is not there"),
                };
            }
        }
    }

    // Parts the index no longer names will not be asked for again.
    kept.parts.retain(|name, _| names.contains(name));
    kept.whole = Some((index.clone(), parts.clone()));
    Ok((Some(index), parts, None))
}

/// Current CPU and memory use of every pod, from the metrics api. Any
/// failure gives an empty answer: use is then left out of the report.
async fn read_usage(client: &Client, namespace: &str) -> BTreeMap<String, Usage> {
    let kind = GroupVersionKind::gvk("metrics.k8s.io", "v1beta1", "PodMetrics");
    let resource = ApiResource::from_gvk_with_plural(&kind, "pods");
    let api: Api<DynamicObject> = Api::namespaced_with(client.clone(), namespace, &resource);

    let mut usage = BTreeMap::new();
    let Ok(found) = api.list(&ListParams::default()).await else {
        return usage;
    };
    for pod_metrics in found.items {
        let Some(name) = pod_metrics.metadata.name.clone() else {
            continue;
        };
        let mut total = Usage::default();
        let containers = pod_metrics.data.get("containers").and_then(|value| value.as_array());
        for container in containers.into_iter().flatten() {
            let used = |resource: &str| {
                container
                    .get("usage")
                    .and_then(|usage| usage.get(resource))
                    .and_then(|value| value.as_str())
            };
            total.cpu_millis += used("cpu").and_then(quantity::cpu_millis).unwrap_or(0);
            total.memory_bytes += used("memory").and_then(quantity::bytes).unwrap_or(0);
        }
        usage.insert(name, total);
    }
    usage
}

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;

    fn owned_by(owners: &[(&str, Option<bool>)]) -> ObjectMeta {
        ObjectMeta {
            name: Some("shop-web-7c9d5b6f4d".to_string()),
            owner_references: Some(
                owners
                    .iter()
                    .map(|(kind, controller)| OwnerReference {
                        kind: kind.to_string(),
                        name: "its-owner".to_string(),
                        controller: *controller,
                        ..Default::default()
                    })
                    .collect(),
            ),
            ..Default::default()
        }
    }

    #[test]
    fn only_a_replica_set_no_deployment_owns_is_read_whole() {
        // A Deployment's, as the Deployment controller marks it.
        assert!(!read_whole(&owned_by(&[("Deployment", Some(true))])));
        // The owner that controls it decides, wherever it is listed.
        assert!(!read_whole(&owned_by(&[("Something", None), ("Deployment", Some(true))])));
        assert!(read_whole(&owned_by(&[("Deployment", None), ("Rollout", Some(true))])));
        // With none marked as controlling, the first listed is taken.
        assert!(!read_whole(&owned_by(&[("Deployment", None)])));
        // Owned by something else, or by nothing: a workload of its own.
        assert!(read_whole(&owned_by(&[("Rollout", Some(true))])));
        assert!(read_whole(&owned_by(&[])));
        assert!(read_whole(&ObjectMeta::default()));
    }
}
