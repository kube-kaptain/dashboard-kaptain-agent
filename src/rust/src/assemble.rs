//! Turns what was read from the namespace into the report: each declared
//! workload with what was found for it, and what was found that nothing
//! declares.
//!
//! Only facts are worked out here. Whether a workload is healthy is the
//! api's to decide.

use crate::cluster::Cluster;
use crate::config::Config;
use crate::declared::{self, Declaration};
use crate::labels::{self, Labels};
use crate::probe;
use crate::quantity;
use crate::report;
use anyhow::{Context, Result};
use k8s_openapi::api::apps::v1::{DaemonSet, Deployment, ReplicaSet, StatefulSet};
use k8s_openapi::api::batch::v1::{CronJob, Job};
use k8s_openapi::api::core::v1::{ContainerStatus, Pod, Service};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, Time};
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use std::collections::{BTreeMap, BTreeSet};

/// A workload's kind and name: what a declaration is matched on.
pub type Key = (String, String);

fn key(kind: &str, name: &str) -> Key {
    (kind.to_string(), name.to_string())
}

fn name_of(meta: &ObjectMeta) -> String {
    meta.name.clone().unwrap_or_default()
}

fn time(value: &Option<Time>) -> Option<String> {
    value.as_ref().map(|time| time.0.to_string())
}

fn empty_labels() -> &'static Labels {
    static EMPTY: Labels = Labels::new();
    &EMPTY
}

pub fn labels_of(meta: &ObjectMeta) -> &Labels {
    meta.labels.as_ref().unwrap_or_else(|| empty_labels())
}

/// The object that controls this one, as its kind and name.
fn controller_of(meta: &ObjectMeta) -> Option<(String, String)> {
    let owners = meta.owner_references.as_ref()?;
    owners
        .iter()
        .find(|owner| owner.controller == Some(true))
        .or_else(|| owners.first())
        .map(|owner| (owner.kind.clone(), owner.name.clone()))
}

/// Which workload each pod belongs to: the thing a person would name, not
/// the ReplicaSet or Job in between. A pod nothing owns is its own workload.
pub fn workload_of_each_pod(cluster: &Cluster) -> BTreeMap<String, Key> {
    let deployment_of: BTreeMap<String, String> = cluster
        .replica_sets
        .iter()
        .filter_map(|replica_set| match controller_of(&replica_set.metadata) {
            Some((kind, owner)) if kind == "Deployment" => Some((name_of(&replica_set.metadata), owner)),
            _ => None,
        })
        .collect();
    let cron_job_of: BTreeMap<String, String> = cluster
        .jobs
        .iter()
        .filter_map(|job| match controller_of(&job.metadata) {
            Some((kind, owner)) if kind == "CronJob" => Some((name_of(&job.metadata), owner)),
            _ => None,
        })
        .collect();

    cluster
        .pods
        .iter()
        .map(|pod| {
            let pod_name = name_of(&pod.metadata);
            let workload = match controller_of(&pod.metadata) {
                Some((kind, owner)) if kind == "ReplicaSet" => match deployment_of.get(&owner) {
                    Some(deployment) => key("Deployment", deployment),
                    None => key("ReplicaSet", &owner),
                },
                Some((kind, owner)) if kind == "Job" => match cron_job_of.get(&owner) {
                    Some(cron_job) => key("CronJob", cron_job),
                    None => key("Job", &owner),
                },
                Some((kind, owner)) if kind == "StatefulSet" || kind == "DaemonSet" => key(&kind, &owner),
                _ => key("Pod", &pod_name),
            };
            (pod_name, workload)
        })
        .collect()
}

/// Whether a pod is serving: ready, and not on its way out.
pub fn is_ready(pod: &Pod) -> bool {
    pod.metadata.deletion_timestamp.is_none()
        && pod
            .status
            .as_ref()
            .and_then(|status| status.conditions.as_ref())
            .is_some_and(|conditions| {
                conditions
                    .iter()
                    .any(|condition| condition.type_ == "Ready" && condition.status == "True")
            })
}

/// Build the report. Fails if the namespace has no declaration to read:
/// without one there is nothing to compare what runs against.
pub async fn report(cluster: &Cluster, config: &Config, observed_at: String) -> Result<report::Report> {
    let index = cluster.content_index.as_deref().with_context(|| {
        format!(
            "ConfigMap {} has no {}: this namespace does not look like a Kaptain environment",
            declared::INDEX_NAME,
            declared::KEY
        )
    })?;
    let declaration: Declaration = declared::parse(index, &cluster.content_parts)?;
    // One environment is one namespace, named for it. A declaration for some
    // other environment is not this one's to report against.
    if declaration.name != config.namespace {
        anyhow::bail!(
            "the content data here is for {}, and this namespace is {}",
            declaration.name,
            config.namespace
        );
    }

    let workload_of = workload_of_each_pod(cluster);
    let mut found = found_workloads(cluster, config, &workload_of);
    attach_services(cluster, config, &workload_of, &mut found).await;

    let mut units = Vec::new();
    for unit in declaration.units {
        let mut workloads = Vec::new();
        for declared in unit.workloads {
            let mut workload = found
                .remove(&key(&declared.kind, &declared.name))
                .unwrap_or_else(|| report::Workload {
                    kind: declared.kind.clone(),
                    name: declared.name.clone(),
                    found: false,
                    ..Default::default()
                });
            workload.path = declared.path;
            workload.project = declared.project;
            workload.version = declared.version.filter(|version| !version.is_empty());
            workloads.push(workload);
        }
        units.push(report::Unit {
            kind: unit.kind,
            name: unit.name,
            short_name: unit.short_name,
            version: unit.version,
            workloads,
        });
    }

    // Each deploy leaves its Jobs behind, one a version, since a Job is never
    // changed in place. One that a deploy of this environment applied, that
    // is no longer declared and has finished, is not an orphan and is not
    // shown: it is an earlier run of something that is declared now. One
    // still running is shown, since it should not be. A Job nothing of ours
    // applied is an orphan whatever its state.
    let left_by_a_deploy: BTreeSet<String> = cluster
        .jobs
        .iter()
        .filter(|job| applied_by_a_deploy(&job.metadata, &config.namespace))
        .map(|job| name_of(&job.metadata))
        .collect();
    let finished_and_ours = |workload: &report::Workload| {
        workload.kind == "Job"
            && left_by_a_deploy.contains(&workload.name)
            && workload.jobs.first().is_some_and(|job| job.state != "running")
    };

    Ok(report::Report {
        api_version: report::API_VERSION,
        environment: report::Environment {
            name: config.namespace.clone(),
            short_name: None,
            kind: declaration.kind,
            version: declaration.version,
        },
        agent: report::Agent {
            version: config.version.clone(),
            sample_period_seconds: config.sample_period_seconds,
            retention_days: config.retention_days,
        },
        observed_at,
        deploy: cluster.deploy_state.as_ref().map(deploy_state),
        units,
        // What is left was found and matched no declaration.
        orphans: found.into_values().filter(|workload| !finished_and_ours(workload)).collect(),
    })
}

/// Whether a deploy of this environment applied the thing. It is the test
/// the deploy's own clean up makes: every apply of a deploy is made under the
/// field manager kaptain/<kind of environment>/<environment>, and an
/// environment is named for its namespace.
fn applied_by_a_deploy(meta: &ObjectMeta, namespace: &str) -> bool {
    meta.managed_fields.iter().flatten().any(|entry| {
        let mut parts = entry.manager.as_deref().unwrap_or_default().split('/');
        parts.next() == Some("kaptain") && parts.next().is_some() && parts.next() == Some(namespace) && parts.next().is_none()
    })
}

fn deploy_state(data: &BTreeMap<String, String>) -> report::Deploy {
    let text = |name: &str| data.get(name).filter(|value| !value.is_empty()).cloned();
    report::Deploy {
        state: text("state"),
        version: text("version"),
        phase: text("phase"),
        lock: text("lock"),
        started_at: text("started"),
        updated_at: text("updated"),
        failed_phase: text("failed-phase"),
        exit_code: text("exit-code").and_then(|code| code.parse().ok()),
        finished_version: text("finished-version"),
        finished_at: text("finished-at"),
    }
}

/// Every workload in the namespace, by kind and name, with its facts and its
/// pods. ReplicaSets that belong to a Deployment and Jobs that belong to a
/// CronJob are not workloads of their own: they show under their owner.
fn found_workloads(
    cluster: &Cluster,
    config: &Config,
    workload_of: &BTreeMap<String, Key>,
) -> BTreeMap<Key, report::Workload> {
    let mut found: BTreeMap<Key, report::Workload> = BTreeMap::new();

    for deployment in &cluster.deployments {
        let workload = deployment_facts(deployment);
        found.insert(key("Deployment", &workload.name), workload);
    }
    for stateful_set in &cluster.stateful_sets {
        let workload = stateful_set_facts(stateful_set);
        found.insert(key("StatefulSet", &workload.name), workload);
    }
    for daemon_set in &cluster.daemon_sets {
        let workload = daemon_set_facts(daemon_set);
        found.insert(key("DaemonSet", &workload.name), workload);
    }
    for replica_set in &cluster.replica_sets {
        if matches!(controller_of(&replica_set.metadata), Some((kind, _)) if kind == "Deployment") {
            continue;
        }
        let workload = replica_set_facts(replica_set);
        found.insert(key("ReplicaSet", &workload.name), workload);
    }
    for cron_job in &cluster.cron_jobs {
        let workload = cron_job_facts(cron_job, &cluster.jobs);
        found.insert(key("CronJob", &workload.name), workload);
    }
    for job in &cluster.jobs {
        if matches!(controller_of(&job.metadata), Some((kind, _)) if kind == "CronJob") {
            continue;
        }
        let name = name_of(&job.metadata);
        found.insert(
            key("Job", &name),
            report::Workload {
                kind: "Job".to_string(),
                name,
                found: true,
                created_at: time(&job.metadata.creation_timestamp),
                jobs: vec![job_facts(job)],
                ..Default::default()
            },
        );
    }

    // The version each workload was applied at, where its own labels say.
    let mut applied: BTreeMap<Key, String> = BTreeMap::new();
    let mut note = |kind: &str, meta: &ObjectMeta| {
        if let Some(version) = version_label(meta) {
            applied.insert(key(kind, &name_of(meta)), version);
        }
    };
    cluster.deployments.iter().for_each(|workload| note("Deployment", &workload.metadata));
    cluster.stateful_sets.iter().for_each(|workload| note("StatefulSet", &workload.metadata));
    cluster.daemon_sets.iter().for_each(|workload| note("DaemonSet", &workload.metadata));

    let current_of = CurrentRevisions::of(cluster);
    for pod in &cluster.pods {
        let pod_name = name_of(&pod.metadata);
        let Some(workload_key) = workload_of.get(&pod_name) else {
            continue;
        };
        let current = current_of.is_current(pod, workload_key);
        let mut facts = pod_facts(pod, cluster, config, current);
        // A pod of its workload's current revision was made from the template
        // the workload now has, so it runs the workload's version whether or
        // not it says so itself. Any other pod is left with what its own
        // labels say: that is all there is to go by for one still around
        // from an earlier revision.
        if current == Some(true) {
            if let Some(version) = applied.get(workload_key) {
                facts.version = Some(version.clone());
            }
        }
        found
            .entry(workload_key.clone())
            // A pod nothing owns, or one whose owner has gone or is of a kind
            // not read here.
            .or_insert_with(|| report::Workload {
                kind: workload_key.0.clone(),
                name: workload_key.1.clone(),
                found: true,
                created_at: time(&pod.metadata.creation_timestamp),
                ..Default::default()
            })
            .pods
            .push(facts);
    }
    for workload in found.values_mut() {
        workload.pods.sort_by(|a, b| a.name.cmp(&b.name));
    }
    found
}

fn deployment_facts(deployment: &Deployment) -> report::Workload {
    let desired = deployment.spec.as_ref().and_then(|spec| spec.replicas).unwrap_or(1) as i64;
    let status = deployment.status.clone().unwrap_or_default();
    let current = status.replicas.unwrap_or(0) as i64;
    let updated = status.updated_replicas.unwrap_or(0) as i64;
    let ready = status.ready_replicas.unwrap_or(0) as i64;
    let available = status.available_replicas.unwrap_or(0) as i64;
    let seen = status.observed_generation.unwrap_or(0) >= deployment.metadata.generation.unwrap_or(0);
    report::Workload {
        kind: "Deployment".to_string(),
        name: name_of(&deployment.metadata),
        found: true,
        created_at: time(&deployment.metadata.creation_timestamp),
        replicas: Some(report::Replicas {
            desired,
            current: Some(current),
            updated: Some(updated),
            ready,
            available: Some(available),
        }),
        // As kubectl rollout status has it: the controller has seen the
        // latest change, every pod is of the new revision, none of an old
        // one is left, and all are available.
        settled: Some(seen && updated == desired && current == desired && available == desired),
        ..Default::default()
    }
}

fn stateful_set_facts(stateful_set: &StatefulSet) -> report::Workload {
    let desired = stateful_set.spec.as_ref().and_then(|spec| spec.replicas).unwrap_or(1) as i64;
    let status = stateful_set.status.clone().unwrap_or_default();
    let ready = status.ready_replicas.unwrap_or(0) as i64;
    let updated = status.updated_replicas.unwrap_or(0) as i64;
    let seen = status.observed_generation.unwrap_or(0) >= stateful_set.metadata.generation.unwrap_or(0);
    let one_revision = status.current_revision.is_some() && status.current_revision == status.update_revision;
    report::Workload {
        kind: "StatefulSet".to_string(),
        name: name_of(&stateful_set.metadata),
        found: true,
        created_at: time(&stateful_set.metadata.creation_timestamp),
        replicas: Some(report::Replicas {
            desired,
            current: Some(status.replicas as i64),
            updated: Some(updated),
            ready,
            available: status.available_replicas.map(|count| count as i64),
        }),
        settled: Some(seen && one_revision && ready == desired),
        ..Default::default()
    }
}

fn daemon_set_facts(daemon_set: &DaemonSet) -> report::Workload {
    let status = daemon_set.status.clone().unwrap_or_default();
    let desired = status.desired_number_scheduled as i64;
    let updated = status.updated_number_scheduled.unwrap_or(0) as i64;
    let available = status.number_available.unwrap_or(0) as i64;
    let seen = status.observed_generation.unwrap_or(0) >= daemon_set.metadata.generation.unwrap_or(0);
    report::Workload {
        kind: "DaemonSet".to_string(),
        name: name_of(&daemon_set.metadata),
        found: true,
        created_at: time(&daemon_set.metadata.creation_timestamp),
        replicas: Some(report::Replicas {
            desired,
            current: Some(status.current_number_scheduled as i64),
            updated: Some(updated),
            ready: status.number_ready as i64,
            available: Some(available),
        }),
        settled: Some(seen && updated == desired && available == desired),
        ..Default::default()
    }
}

fn replica_set_facts(replica_set: &ReplicaSet) -> report::Workload {
    let desired = replica_set.spec.as_ref().and_then(|spec| spec.replicas).unwrap_or(1) as i64;
    let status = replica_set.status.clone().unwrap_or_default();
    report::Workload {
        kind: "ReplicaSet".to_string(),
        name: name_of(&replica_set.metadata),
        found: true,
        created_at: time(&replica_set.metadata.creation_timestamp),
        replicas: Some(report::Replicas {
            desired,
            current: Some(status.replicas as i64),
            updated: None,
            ready: status.ready_replicas.unwrap_or(0) as i64,
            available: status.available_replicas.map(|count| count as i64),
        }),
        ..Default::default()
    }
}

fn cron_job_facts(cron_job: &CronJob, jobs: &[Job]) -> report::Workload {
    let name = name_of(&cron_job.metadata);
    let spec = &cron_job.spec;
    let status = cron_job.status.as_ref();
    let mut owned: Vec<report::Job> = jobs
        .iter()
        .filter(|job| matches!(controller_of(&job.metadata), Some((kind, owner)) if kind == "CronJob" && owner == name))
        .map(job_facts)
        .collect();
    // Newest first, as their names sort: a CronJob names each Job for the
    // minute it was due.
    owned.sort_by(|a, b| b.name.cmp(&a.name));
    report::Workload {
        kind: "CronJob".to_string(),
        name,
        found: true,
        created_at: time(&cron_job.metadata.creation_timestamp),
        cron_job: Some(report::CronJob {
            schedule: Some(spec.schedule.clone()),
            suspended: spec.suspend,
            last_scheduled_at: status.and_then(|status| time(&status.last_schedule_time)),
            last_successful_at: status.and_then(|status| time(&status.last_successful_time)),
        }),
        jobs: owned,
        ..Default::default()
    }
}

fn job_facts(job: &Job) -> report::Job {
    let status = job.status.clone().unwrap_or_default();
    let condition = |wanted: &str| {
        status
            .conditions
            .iter()
            .flatten()
            .find(|condition| condition.type_ == wanted && condition.status == "True")
    };
    let failed_for_good = condition("Failed");
    let state = if condition("Complete").is_some() {
        "completed"
    } else if failed_for_good.is_some() {
        "failed"
    } else {
        "running"
    };
    report::Job {
        name: name_of(&job.metadata),
        state,
        active: status.active.unwrap_or(0) as i64,
        succeeded: status.succeeded.unwrap_or(0) as i64,
        failed: status.failed.unwrap_or(0) as i64,
        started_at: time(&status.start_time),
        finished_at: time(&status.completion_time)
            .or_else(|| failed_for_good.and_then(|condition| time(&condition.last_transition_time))),
    }
}

/// What each kind of workload now wants its pods to be, so that a pod can be
/// told from one left over from before a rollout.
struct CurrentRevisions {
    /// Deployment name to the ReplicaSet of its newest revision
    replica_set: BTreeMap<String, String>,
    /// StatefulSet name to the revision it is rolling to
    stateful_set: BTreeMap<String, String>,
    /// DaemonSet name to its generation
    daemon_set: BTreeMap<String, String>,
}

impl CurrentRevisions {
    fn of(cluster: &Cluster) -> CurrentRevisions {
        let mut newest: BTreeMap<String, (i64, String)> = BTreeMap::new();
        for replica_set in &cluster.replica_sets {
            let Some((kind, deployment)) = controller_of(&replica_set.metadata) else {
                continue;
            };
            if kind != "Deployment" {
                continue;
            }
            let revision = replica_set
                .metadata
                .annotations
                .as_ref()
                .and_then(|annotations| annotations.get("deployment.kubernetes.io/revision"))
                .and_then(|revision| revision.parse::<i64>().ok())
                .unwrap_or(0);
            let entry = newest.entry(deployment).or_insert((-1, String::new()));
            if revision > entry.0 {
                *entry = (revision, name_of(&replica_set.metadata));
            }
        }
        CurrentRevisions {
            replica_set: newest.into_iter().map(|(deployment, (_, name))| (deployment, name)).collect(),
            stateful_set: cluster
                .stateful_sets
                .iter()
                .filter_map(|stateful_set| {
                    let revision = stateful_set.status.as_ref()?.update_revision.clone()?;
                    Some((name_of(&stateful_set.metadata), revision))
                })
                .collect(),
            daemon_set: cluster
                .daemon_sets
                .iter()
                .filter_map(|daemon_set| {
                    Some((name_of(&daemon_set.metadata), daemon_set.metadata.generation?.to_string()))
                })
                .collect(),
        }
    }

    /// Whether a pod is of the revision its workload now wants. None where
    /// that cannot be told, or does not apply.
    fn is_current(&self, pod: &Pod, workload: &Key) -> Option<bool> {
        let pod_labels = labels_of(&pod.metadata);
        match workload.0.as_str() {
            "Deployment" => {
                let wanted = self.replica_set.get(&workload.1)?;
                let (_, owner) = controller_of(&pod.metadata)?;
                Some(&owner == wanted)
            }
            "StatefulSet" => {
                let wanted = self.stateful_set.get(&workload.1)?;
                Some(pod_labels.get("controller-revision-hash")? == wanted)
            }
            "DaemonSet" => {
                let wanted = self.daemon_set.get(&workload.1)?;
                Some(pod_labels.get("pod-template-generation")? == wanted)
            }
            _ => None,
        }
    }
}

/// The version a workload or a pod says it is, on its own labels.
fn version_label(meta: &ObjectMeta) -> Option<String> {
    let labels = labels_of(meta);
    labels
        .get("kaptain.org/version")
        .or_else(|| labels.get("app.kubernetes.io/version"))
        .cloned()
}

/// The most a termination message is sent at, in characters. Kubernetes
/// keeps no more than this many bytes of one.
const TERMINATION_MESSAGE_LIMIT: usize = 4096;

/// How the run before a pod's most recent restart ended: the last
/// terminated state of whichever container finished last. None where no
/// container has restarted.
fn last_restart(statuses: &[&ContainerStatus], with_message: bool) -> Option<report::LastRestart> {
    let (container, ended) = statuses
        .iter()
        .filter_map(|container| Some((container, container.last_state.as_ref()?.terminated.as_ref()?)))
        .max_by_key(|(_, ended)| ended.finished_at.clone())?;
    let message = ended
        .message
        .as_deref()
        .filter(|_| with_message)
        .map(str::trim)
        .filter(|message| !message.is_empty())
        .map(|message| message.chars().take(TERMINATION_MESSAGE_LIMIT).collect());
    Some(report::LastRestart {
        container: container.name.clone(),
        reason: ended.reason.clone().filter(|reason| !reason.is_empty()),
        exit_code: ended.exit_code,
        signal: ended.signal.filter(|signal| *signal > 0),
        started_at: time(&ended.started_at),
        finished_at: time(&ended.finished_at),
        message,
    })
}

fn pod_facts(pod: &Pod, cluster: &Cluster, config: &Config, current: Option<bool>) -> report::Pod {
    let name = name_of(&pod.metadata);
    let status = pod.status.clone().unwrap_or_default();
    let statuses: Vec<_> = status
        .init_container_statuses
        .iter()
        .flatten()
        .chain(status.container_statuses.iter().flatten())
        .collect();

    // Why it is not running normally, where a container says so
    let waiting = statuses
        .iter()
        .find_map(|container| container.state.as_ref()?.waiting.as_ref()?.reason.clone());
    let terminated = statuses
        .iter()
        .find_map(|container| container.state.as_ref()?.terminated.as_ref()?.reason.clone())
        .filter(|reason| reason != "Completed");
    let reason = waiting.or(terminated).or(status.reason.clone());

    let restarts: i64 = statuses.iter().map(|container| container.restart_count as i64).sum();
    let last_restart_at = statuses
        .iter()
        .filter_map(|container| container.last_state.as_ref()?.terminated.as_ref()?.finished_at.clone())
        .max()
        .map(|time| time.0.to_string());
    let last_restart = last_restart(&statuses, config.record_termination_message_on_restart);

    let phase = status.phase.clone().unwrap_or_else(|| "Unknown".to_string());
    let finished_at = if phase == "Succeeded" || phase == "Failed" {
        statuses
            .iter()
            .filter_map(|container| container.state.as_ref()?.terminated.as_ref()?.finished_at.clone())
            .max()
            .map(|time| time.0.to_string())
    } else {
        None
    };

    let version = version_label(&pod.metadata);

    let job = match controller_of(&pod.metadata) {
        Some((kind, owner)) if kind == "Job" => Some(owner),
        _ => None,
    };

    report::Pod {
        name: name.clone(),
        phase,
        reason,
        ready: is_ready(pod),
        terminating: pod.metadata.deletion_timestamp.as_ref().map(|_| true),
        current,
        restarts,
        last_restart_at,
        last_restart,
        created_at: time(&pod.metadata.creation_timestamp),
        started_at: time(&status.start_time),
        finished_at,
        version,
        job,
        resources: pod_resources(pod, cluster, &name),
    }
}

/// What a pod asks for, may use at most, and is using: summed over its
/// containers. A figure is left out where no container sets it.
fn pod_resources(pod: &Pod, cluster: &Cluster, pod_name: &str) -> Option<report::Resources> {
    let spec = pod.spec.as_ref()?;

    // The sum of one resource's request or limit, over the containers that
    // give one
    let total = |limits: bool, resource: &str, parse: fn(&str) -> Option<u64>| -> Option<u64> {
        let mut sum: Option<u64> = None;
        for container in &spec.containers {
            let Some(resources) = container.resources.as_ref() else {
                continue;
            };
            let amounts = if limits { resources.limits.as_ref() } else { resources.requests.as_ref() };
            if let Some(amount) = amounts.and_then(|amounts| amounts.get(resource)).and_then(|q| parse(&q.0)) {
                sum = Some(sum.unwrap_or(0) + amount);
            }
        }
        sum
    };

    let usage = cluster.usage.get(pod_name);

    // What its volume claims ask for
    let mut volume: Option<u64> = None;
    for claim_name in spec
        .volumes
        .iter()
        .flatten()
        .filter_map(|volume| Some(volume.persistent_volume_claim.as_ref()?.claim_name.clone()))
    {
        let asked = cluster
            .volume_claims
            .iter()
            .find(|claim| claim.metadata.name.as_deref() == Some(claim_name.as_str()))
            .and_then(|claim| claim.spec.as_ref()?.resources.as_ref()?.requests.as_ref()?.get("storage").cloned())
            .and_then(|quantity| quantity::bytes(&quantity.0));
        if let Some(asked) = asked {
            volume = Some(volume.unwrap_or(0) + asked);
        }
    }

    let cpu = report::Resource {
        request: total(false, "cpu", quantity::cpu_millis),
        limit: total(true, "cpu", quantity::cpu_millis),
        in_use: usage.map(|usage| usage.cpu_millis),
    };
    let memory = report::Resource {
        request: total(false, "memory", quantity::bytes),
        limit: total(true, "memory", quantity::bytes),
        in_use: usage.map(|usage| usage.memory_bytes),
    };
    let on_disk = cluster.disk.get(pod_name);
    let disk = report::Disk {
        request: total(false, "ephemeral-storage", quantity::bytes),
        limit: total(true, "ephemeral-storage", quantity::bytes),
        in_use: on_disk.and_then(|on_disk| on_disk.ephemeral),
        volume,
        volume_use: on_disk.and_then(|on_disk| on_disk.volumes),
    };

    let some_cpu = cpu.request.is_some() || cpu.limit.is_some() || cpu.in_use.is_some();
    let some_memory = memory.request.is_some() || memory.limit.is_some() || memory.in_use.is_some();
    let some_disk = disk.request.is_some()
        || disk.limit.is_some()
        || disk.in_use.is_some()
        || disk.volume.is_some()
        || disk.volume_use.is_some();
    if !(some_cpu || some_memory || some_disk) {
        return None;
    }
    Some(report::Resources {
        cpu: some_cpu.then_some(cpu),
        memory: some_memory.then_some(memory),
        disk: some_disk.then_some(disk),
    })
}

/// A Service the agent would try, with the pods behind it.
pub struct Probed<'a> {
    pub service: &'a Service,
    pub name: String,
    /// Every pod its selector selects
    pub pods: Vec<&'a Pod>,
}

/// Every Service that selects pods in the namespace. One that selects
/// nothing belongs to no workload, and one that only names an address
/// outside the cluster has nothing here to try.
pub fn probed_services(cluster: &Cluster) -> Vec<Probed<'_>> {
    cluster
        .services
        .iter()
        .filter_map(|service| {
            let spec = service.spec.as_ref()?;
            if spec.type_.as_deref() == Some("ExternalName") {
                return None;
            }
            let selector = spec.selector.as_ref()?;
            let pods: Vec<&Pod> = cluster
                .pods
                .iter()
                .filter(|pod| labels::selected_by_map(selector, labels_of(&pod.metadata)))
                .collect();
            if pods.is_empty() {
                return None;
            }
            Some(Probed {
                service,
                name: name_of(&service.metadata),
                pods,
            })
        })
        .collect()
}

/// The port a Service port goes to on a pod: a number, or a name the pod's
/// containers give a number to.
pub fn target_port(port: &k8s_openapi::api::core::v1::ServicePort, pod: &Pod) -> Option<u16> {
    match port.target_port.as_ref() {
        None => u16::try_from(port.port).ok(),
        Some(IntOrString::Int(number)) => u16::try_from(*number).ok(),
        Some(IntOrString::String(wanted)) => pod
            .spec
            .as_ref()?
            .containers
            .iter()
            .flat_map(|container| container.ports.iter().flatten())
            .find(|container_port| container_port.name.as_deref() == Some(wanted.as_str()))
            .and_then(|container_port| u16::try_from(container_port.container_port).ok()),
    }
}

/// Try each Service and record what came of it against every workload it
/// selects pods of.
async fn attach_services(
    cluster: &Cluster,
    config: &Config,
    workload_of: &BTreeMap<String, Key>,
    found: &mut BTreeMap<Key, report::Workload>,
) {
    for probed in probed_services(cluster) {
        let Some(spec) = probed.service.spec.as_ref() else {
            continue;
        };
        let excluded = config.do_not_probe.iter().any(|name| *name == probed.name);
        let ready_pod = probed.pods.iter().copied().find(|pod| is_ready(pod));
        // A Service with an address of its own is tried there. One without
        // is tried at a pod behind it.
        let cluster_ip = spec
            .cluster_ip
            .as_deref()
            .filter(|address| !address.is_empty() && *address != "None");

        let mut ports = Vec::new();
        for port in spec.ports.iter().flatten() {
            let Ok(number) = u16::try_from(port.port) else {
                continue;
            };
            let tcp = port.protocol.as_deref().unwrap_or("TCP") == "TCP";
            let result = if excluded {
                "excluded"
            } else if !tcp {
                "not-tested"
            } else {
                match (ready_pod, cluster_ip) {
                    // Nothing ready behind it: for a Job between runs that is
                    // as it should be, and for anything else it is already
                    // plain from the pods.
                    (None, _) => "not-tested",
                    (Some(_), Some(address)) => probe::connect(address, number).await,
                    (Some(pod), None) => {
                        let address = pod.status.as_ref().and_then(|status| status.pod_ip.clone());
                        match (address, target_port(port, pod)) {
                            (Some(address), Some(target)) => probe::connect(&address, target).await,
                            _ => "not-tested",
                        }
                    }
                }
            };
            ports.push(report::ServicePort {
                port: number,
                name: port.name.clone(),
                result,
            });
        }

        let mut workloads: Vec<&Key> = probed
            .pods
            .iter()
            .filter_map(|pod| workload_of.get(&name_of(&pod.metadata)))
            .collect();
        workloads.sort();
        workloads.dedup();
        for workload in workloads {
            if let Some(entry) = found.get_mut(workload) {
                entry.services.push(report::Service {
                    name: probed.name.clone(),
                    ports: ports
                        .iter()
                        .map(|port| report::ServicePort {
                            port: port.port,
                            name: port.name.clone(),
                            result: port.result,
                        })
                        .collect(),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn from<T: serde::de::DeserializeOwned>(value: serde_json::Value) -> T {
        serde_json::from_value(value).expect("the test's own object should be well formed")
    }

    fn config() -> Config {
        Config {
            namespace: "run-shop-test".to_string(),
            api_url: "https://dashboard.example.com".to_string(),
            token: "not-a-real-token".to_string(),
            edge_key: None,
            sample_period_seconds: 60,
            retention_days: 21,
            // Named here so that the test opens no connection.
            do_not_probe: vec!["shop-web".to_string()],
            record_termination_message_on_restart: true,
            api_ca_pem: None,
            worker_threads: 1,
            version: "1.1".to_string(),
            pod_name: None,
            health_port: 8080,
        }
    }

    fn pod(name: &str, owner: Option<(&str, &str)>, labels: serde_json::Value, status: serde_json::Value) -> Pod {
        let owners = match owner {
            Some((kind, owner)) => json!([{
                "apiVersion": "v1", "kind": kind, "name": owner, "uid": "0", "controller": true
            }]),
            None => json!([]),
        };
        from(json!({
            "metadata": {
                "name": name,
                "labels": labels,
                "ownerReferences": owners,
                "creationTimestamp": "2026-12-09T14:05:02Z"
            },
            "spec": { "containers": [{
                "name": "default-app",
                "resources": {
                    "requests": { "cpu": "250m", "memory": "256Mi", "ephemeral-storage": "100Mi" },
                    "limits": { "memory": "512Mi" }
                }
            }] },
            "status": status
        }))
    }

    fn running(restarts: i32) -> serde_json::Value {
        let mut container = json!({
            "name": "default-app", "image": "example", "imageID": "", "ready": true,
            "restartCount": restarts, "state": { "running": { "startedAt": "2026-12-09T14:05:03Z" } }
        });
        if restarts > 0 {
            container["lastState"] = json!({ "terminated": {
                "exitCode": 1, "reason": "Error", "message": "could not reach the database\n",
                "startedAt": "2026-12-10T04:39:02Z", "finishedAt": "2026-12-10T08:51:17Z"
            } });
        }
        json!({
            "phase": "Running",
            "podIP": "10.0.0.9",
            "startTime": "2026-12-09T14:05:03Z",
            "conditions": [{ "type": "Ready", "status": "True" }],
            "containerStatuses": [container]
        })
    }

    fn cluster() -> Cluster {
        // The same documents the build checks against the released schemas.
        let content_index = include_str!("../fixtures/content-data/small/index.yaml");
        let content_part = include_str!("../fixtures/content-data/small/part-1.yaml");
        let owned_by_deployment = |name: &str, revision: &str| -> ReplicaSet {
            from(json!({
                "metadata": {
                    "name": name,
                    "annotations": { "deployment.kubernetes.io/revision": revision },
                    "ownerReferences": [{
                        "apiVersion": "apps/v1", "kind": "Deployment", "name": "shop-web", "uid": "0", "controller": true
                    }]
                }
            }))
        };
        Cluster {
            deployments: vec![
                from(json!({
                    "metadata": { "name": "shop-web", "generation": 3, "creationTimestamp": "2026-09-01T08:00:00Z" },
                    "spec": { "replicas": 2, "selector": {}, "template": {} },
                    "status": {
                        "observedGeneration": 3, "replicas": 3, "updatedReplicas": 2,
                        "readyReplicas": 3, "availableReplicas": 3
                    }
                })),
                // Running, and declared nowhere
                from(json!({
                    "metadata": { "name": "stray" },
                    "spec": { "replicas": 1, "selector": {}, "template": {} },
                    "status": { "replicas": 1, "updatedReplicas": 1, "readyReplicas": 1, "availableReplicas": 1 }
                })),
            ],
            stateful_sets: vec![],
            daemon_sets: vec![],
            replica_sets: vec![
                owned_by_deployment("shop-web-new", "2"),
                owned_by_deployment("shop-web-old", "1"),
            ],
            jobs: vec![from(json!({
                "metadata": {
                    "name": "shop-report-29422620",
                    "ownerReferences": [{
                        "apiVersion": "batch/v1", "kind": "CronJob", "name": "shop-report", "uid": "0", "controller": true
                    }]
                },
                "status": {
                    "succeeded": 1,
                    "startTime": "2026-12-10T09:00:00Z",
                    "completionTime": "2026-12-10T09:00:42Z",
                    "conditions": [{ "type": "Complete", "status": "True" }]
                }
            }))],
            cron_jobs: vec![from(json!({
                "metadata": { "name": "shop-report" },
                "spec": { "schedule": "0 * * * *", "jobTemplate": {} },
                "status": { "lastScheduleTime": "2026-12-10T09:00:00Z" }
            }))],
            pods: vec![
                pod(
                    "shop-web-new-x2k8q",
                    Some(("ReplicaSet", "shop-web-new")),
                    json!({ "app": "shop-web", "kaptain.org/version": "2.3.1" }),
                    running(4),
                ),
                pod(
                    "shop-web-old-m4t7z",
                    Some(("ReplicaSet", "shop-web-old")),
                    json!({ "app": "shop-web", "kaptain.org/version": "2.3.0" }),
                    running(0),
                ),
                pod(
                    "shop-report-29422620-h7q2d",
                    Some(("Job", "shop-report-29422620")),
                    json!({}),
                    json!({
                        "phase": "Succeeded",
                        "containerStatuses": [{
                            "name": "default-app", "image": "example", "imageID": "", "ready": false, "restartCount": 0,
                            "state": { "terminated": {
                                "exitCode": 0, "reason": "Completed", "finishedAt": "2026-12-10T09:00:42Z"
                            } }
                        }]
                    }),
                ),
                // A pod nothing owns
                pod("debug-shell", None, json!({}), running(0)),
            ],
            services: vec![from(json!({
                "metadata": { "name": "shop-web" },
                "spec": {
                    "clusterIP": "10.96.0.20",
                    "selector": { "app": "shop-web" },
                    "ports": [{ "name": "http", "port": 80, "targetPort": 8080, "protocol": "TCP" }]
                }
            }))],
            network_policies: vec![],
            volume_claims: vec![],
            usage: [(
                "shop-web-new-x2k8q".to_string(),
                crate::cluster::Usage {
                    cpu_millis: 180,
                    memory_bytes: 301_989_888,
                },
            )]
            .into_iter()
            .collect(),
            disk: [
                (
                    "shop-web-new-x2k8q".to_string(),
                    crate::kubelet::DiskUse {
                        ephemeral: Some(31_457_280),
                        volumes: None,
                    },
                ),
                (
                    "shop-web-old-m4t7z".to_string(),
                    crate::kubelet::DiskUse {
                        ephemeral: Some(5_242_880),
                        volumes: None,
                    },
                ),
            ]
            .into_iter()
            .collect(),
            disk_notes: vec![],
            content_index: Some(content_index.to_string()),
            content_parts: vec![content_part.to_string()],
            declaration_note: None,
            deploy_state: Some(
                [
                    ("state", "stable"),
                    ("version", "1.8.0"),
                    ("finished-version", "1.8.0"),
                    ("finished-at", "2026-12-09T14:09:40Z"),
                    ("exit-code", ""),
                ]
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ),
        }
    }

    #[tokio::test]
    async fn a_namespace_becomes_a_report() {
        let report = report(&cluster(), &config(), "2026-12-10T09:30:00Z".to_string())
            .await
            .unwrap();

        assert_eq!(report.environment.name, "run-shop-test");
        assert_eq!(report.environment.version, "1.8.0");
        assert_eq!(report.units.len(), 1);
        let product = &report.units[0];
        assert_eq!(product.short_name.as_deref(), Some("shop"));
        let by_name = |name: &str| product.workloads.iter().find(|w| w.name == name).unwrap();

        // Found, part way through a rollout: an old pod is still there
        let web = by_name("shop-web");
        assert!(web.found);
        assert_eq!(web.version.as_deref(), Some("2.3.1"));
        assert_eq!(web.settled, Some(false));
        assert_eq!(web.pods.len(), 2);
        let new_pod = web.pods.iter().find(|p| p.name == "shop-web-new-x2k8q").unwrap();
        let old_pod = web.pods.iter().find(|p| p.name == "shop-web-old-m4t7z").unwrap();
        assert_eq!(new_pod.current, Some(true));
        assert_eq!(old_pod.current, Some(false));
        // Each says its own version, and the old one's is all that tells
        // what it is still running.
        assert_eq!(new_pod.version.as_deref(), Some("2.3.1"));
        assert_eq!(old_pod.version.as_deref(), Some("2.3.0"));
        assert_eq!(new_pod.restarts, 4);
        assert_eq!(new_pod.last_restart_at.as_deref(), Some("2026-12-10T08:51:17Z"));
        assert_eq!(
            serde_json::to_value(new_pod.last_restart.as_ref().unwrap()).unwrap(),
            json!({
                "container": "default-app",
                "reason": "Error",
                "exitCode": 1,
                "startedAt": "2026-12-10T04:39:02Z",
                "finishedAt": "2026-12-10T08:51:17Z",
                "message": "could not reach the database"
            })
        );
        assert!(old_pod.last_restart.is_none());
        let resources = new_pod.resources.as_ref().unwrap();
        assert_eq!(resources.cpu.as_ref().unwrap().request, Some(250));
        assert_eq!(resources.cpu.as_ref().unwrap().in_use, Some(180));
        assert_eq!(resources.memory.as_ref().unwrap().limit, Some(536_870_912));
        assert_eq!(resources.disk.as_ref().unwrap().request, Some(104_857_600));
        // Its Service was named as one not to try
        assert_eq!(web.services.len(), 1);
        assert_eq!(web.services[0].ports[0].result, "excluded");

        // Declared, and not there
        let worker = by_name("shop-worker");
        assert!(!worker.found);
        assert!(worker.pods.is_empty());

        // A CronJob shows the Jobs it has left, and their pods
        let report_job = by_name("shop-report");
        assert!(report_job.found);
        assert_eq!(report_job.jobs.len(), 1);
        assert_eq!(report_job.jobs[0].state, "completed");
        assert_eq!(report_job.pods.len(), 1);
        assert_eq!(report_job.pods[0].job.as_deref(), Some("shop-report-29422620"));
        assert_eq!(report_job.pods[0].finished_at.as_deref(), Some("2026-12-10T09:00:42Z"));

        // Found and declared nowhere: a workload, and a pod nothing owns
        let orphans: Vec<(&str, &str)> = report.orphans.iter().map(|w| (w.kind.as_str(), w.name.as_str())).collect();
        assert_eq!(orphans, vec![("Deployment", "stray"), ("Pod", "debug-shell")]);

        let deploy = report.deploy.as_ref().unwrap();
        assert_eq!(deploy.state.as_deref(), Some("stable"));
        assert_eq!(deploy.exit_code, None);

        // The whole report as it is sent is kept in a file, and the build
        // checks that file against the released report schema. So what is
        // built here has to be what is kept there. Where the report changes
        // on purpose, the file takes what is printed.
        let built = serde_json::to_string_pretty(&report).unwrap();
        let kept = include_str!("../fixtures/report/full.json");
        if built.trim_end() != kept.trim_end() {
            println!("REPORT-JSON-BEGIN");
            println!("{built}");
            println!("REPORT-JSON-END");
            panic!("the report built is not the one kept in fixtures/report/full.json: it is printed above");
        }
    }

    #[tokio::test]
    async fn what_a_pods_node_says_it_has_on_disk_is_reported() {
        let mut cluster = cluster();
        cluster.disk.insert(
            "shop-web-new-x2k8q".to_string(),
            crate::kubelet::DiskUse {
                ephemeral: Some(31_457_280),
                volumes: Some(4_294_967_296),
            },
        );
        // Its node could not be asked.
        cluster.disk.remove("shop-web-old-m4t7z");
        let report = report(&cluster, &config(), "2026-12-10T09:30:00Z".to_string())
            .await
            .unwrap();
        let disk_of = |name: &str| {
            report
                .units
                .iter()
                .flat_map(|unit| unit.workloads.iter())
                .flat_map(|workload| workload.pods.iter())
                .find(|pod| pod.name == name)
                .and_then(|pod| pod.resources.as_ref())
                .and_then(|resources| resources.disk.as_ref())
                .map(|disk| (disk.request, disk.in_use, disk.volume_use))
        };
        assert_eq!(
            disk_of("shop-web-new-x2k8q"),
            Some((Some(104_857_600), Some(31_457_280), Some(4_294_967_296)))
        );
        // What it asks for is still said. Only use is left out.
        assert_eq!(disk_of("shop-web-old-m4t7z"), Some((Some(104_857_600), None, None)));
    }

    #[tokio::test]
    async fn a_pod_of_the_current_revision_takes_its_workloads_version() {
        let mut cluster = cluster();
        // The workload says what version it was applied at, and its pods say
        // nothing, as with a package whose pod template carries no version.
        cluster.deployments[0].metadata.labels =
            Some([("kaptain.org/version".to_string(), "2.3.1".to_string())].into_iter().collect());
        cluster.pods[0].metadata.labels = None;
        cluster.pods[1].metadata.labels = None;

        let report = report(&cluster, &config(), "2026-12-10T09:30:00Z".to_string())
            .await
            .unwrap();
        let web = report.units[0].workloads.iter().find(|w| w.name == "shop-web").unwrap();
        let version_of = |name: &str| web.pods.iter().find(|p| p.name == name).unwrap().version.clone();
        assert_eq!(version_of("shop-web-new-x2k8q").as_deref(), Some("2.3.1"));
        // One left from an earlier revision was not made from the template
        // the workload has now, so nothing is claimed for it.
        assert_eq!(version_of("shop-web-old-m4t7z"), None);
    }

    #[tokio::test]
    async fn a_job_an_earlier_deploy_left_is_no_orphan_once_it_has_finished() {
        let mut cluster = cluster();
        // A declaration with a Job of its own in it: shop-seed.
        cluster.content_index = Some(include_str!("../fixtures/content-data/full/index.yaml").to_string());
        cluster.content_parts = vec![
            include_str!("../fixtures/content-data/full/part-1.yaml").to_string(),
            include_str!("../fixtures/content-data/full/part-2.yaml").to_string(),
        ];
        // A Job as whoever applied it left it, by the field manager on it.
        let job = |name: &str, manager: &str, status: serde_json::Value| -> Job {
            from(json!({
                "metadata": {
                    "name": name,
                    "creationTimestamp": "2026-11-02T10:00:00Z",
                    "managedFields": [
                        { "manager": "kube-controller-manager", "operation": "Update" },
                        { "manager": manager, "operation": "Apply" }
                    ]
                },
                "status": status
            }))
        };
        let complete = || json!({ "succeeded": 1, "conditions": [{ "type": "Complete", "status": "True" }] });
        let failed = || json!({ "failed": 3, "conditions": [{ "type": "Failed", "status": "True" }] });
        let ours = "kaptain/env/run-shop-test";

        // Declared now.
        cluster.jobs.push(job("shop-seed", ours, complete()));
        // Left by earlier deploys of this environment, and finished: one
        // whose pod is still there, one whose pod has gone, one that failed.
        cluster.jobs.push(job("shop-seed-1-7-9", ours, complete()));
        cluster.pods.push(pod("shop-seed-1-7-9-k2j4h", Some(("Job", "shop-seed-1-7-9")), json!({}), running(0)));
        cluster.jobs.push(job("shop-seed-1-7-5", ours, complete()));
        cluster.jobs.push(job("shop-seed-1-7-1", ours, failed()));
        // Left by an earlier deploy and still going.
        cluster.jobs.push(job("shop-seed-1-7-8", ours, json!({ "active": 1 })));
        // Applied by hand, and by a deploy of some other environment.
        cluster.jobs.push(job("shop-seed-by-hand", "kubectl-client-side-apply", complete()));
        cluster.jobs.push(job("shop-seed-elsewhere", "kaptain/env/run-shop-prod", complete()));

        let report = report(&cluster, &config(), "2026-12-10T09:30:00Z".to_string())
            .await
            .unwrap();

        let declared = report
            .units
            .iter()
            .flat_map(|unit| unit.workloads.iter())
            .find(|workload| workload.kind == "Job" && workload.name == "shop-seed")
            .expect("the declared Job is reported");
        assert!(declared.found);

        let orphan_jobs: Vec<&str> = report
            .orphans
            .iter()
            .filter(|workload| workload.kind == "Job")
            .map(|workload| workload.name.as_str())
            .collect();
        assert_eq!(orphan_jobs, vec!["shop-seed-1-7-8", "shop-seed-by-hand", "shop-seed-elsewhere"]);
        // The pod of a finished Job that is left out goes with it.
        assert!(report.orphans.iter().all(|workload| workload.name != "shop-seed-1-7-9"));
    }

    #[test]
    fn the_last_restart_is_the_container_that_finished_last() {
        let container = |name: &str, last: serde_json::Value| -> ContainerStatus {
            from(json!({
                "name": name, "image": "example", "imageID": "", "ready": true, "restartCount": 1,
                "state": { "running": { "startedAt": "2026-12-10T09:00:00Z" } },
                "lastState": last
            }))
        };
        let never = container("steady", json!({}));
        let earlier = container("sidecar", json!({ "terminated": {
            "exitCode": 2, "reason": "Error", "finishedAt": "2026-12-10T07:00:00Z"
        } }));
        let later = container("default-app", json!({ "terminated": {
            "exitCode": 137, "reason": "OOMKilled", "signal": 0, "message": "  \n",
            "startedAt": "2026-12-10T04:39:02Z", "finishedAt": "2026-12-10T08:51:17Z"
        } }));
        // One Kubernetes lost track of says only how it ended.
        let lost = container("lost", json!({ "terminated": { "exitCode": 137, "reason": "ContainerStatusUnknown" } }));

        let found = last_restart(&[&never, &later, &earlier, &lost], true).unwrap();
        assert_eq!(
            serde_json::to_value(&found).unwrap(),
            json!({
                "container": "default-app",
                "reason": "OOMKilled",
                "exitCode": 137,
                "startedAt": "2026-12-10T04:39:02Z",
                "finishedAt": "2026-12-10T08:51:17Z"
            })
        );
        assert_eq!(
            serde_json::to_value(last_restart(&[&lost], true).unwrap()).unwrap(),
            json!({ "container": "lost", "reason": "ContainerStatusUnknown", "exitCode": 137 })
        );
        assert!(last_restart(&[&never], true).is_none());
    }

    #[test]
    fn a_termination_message_is_sent_only_where_the_agent_is_set_to() {
        let container: ContainerStatus = from(json!({
            "name": "default-app", "image": "example", "imageID": "", "ready": true, "restartCount": 1,
            "lastState": { "terminated": {
                "exitCode": 1, "reason": "Error", "message": "x".repeat(5000),
                "finishedAt": "2026-12-10T08:51:17Z"
            } }
        }));
        let sent = last_restart(&[&container], true).unwrap();
        assert_eq!(sent.message.unwrap().chars().count(), TERMINATION_MESSAGE_LIMIT);
        let kept_back = last_restart(&[&container], false).unwrap();
        assert_eq!(kept_back.message, None);
        assert_eq!(kept_back.exit_code, 1);
    }

    #[test]
    fn a_deploys_field_manager_is_told_from_any_other() {
        let with = |manager: &str| -> ObjectMeta {
            from(json!({ "name": "x", "managedFields": [{ "manager": manager, "operation": "Apply" }] }))
        };
        assert!(applied_by_a_deploy(&with("kaptain/env/run-shop-test"), "run-shop-test"));
        assert!(applied_by_a_deploy(&with("kaptain/meta-env/run-platform-a"), "run-platform-a"));
        assert!(!applied_by_a_deploy(&with("kaptain/env/run-shop-test"), "run-shop"));
        assert!(!applied_by_a_deploy(&with("kaptain/env/run-shop-test/more"), "run-shop-test"));
        assert!(!applied_by_a_deploy(&with("kubectl-client-side-apply"), "run-shop-test"));
        assert!(!applied_by_a_deploy(&with("helm"), "run-shop-test"));
        assert!(!applied_by_a_deploy(&from(json!({ "name": "x" })), "run-shop-test"));
    }

    #[tokio::test]
    async fn a_declaration_for_another_environment_is_refused() {
        let mut config = config();
        config.namespace = "run-shop-prod".to_string();
        let error = report(&cluster(), &config, "2026-12-10T09:30:00Z".to_string())
            .await
            .err()
            .expect("it should refuse");
        assert!(error.to_string().contains("run-shop-test"));
    }
}
