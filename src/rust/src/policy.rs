//! The check the agent makes once, when it starts: whether a NetworkPolicy
//! stands between it and a workload it is about to try.
//!
//! A connection that a policy drops looks the same as one that nothing
//! answers. Left unchecked, every workload behind a policy would be reported
//! as not reachable, which says something false. So the agent reads the
//! policies in its namespace, works out which workloads are closed to it,
//! and refuses to start if any are, naming them and saying what to do.
//!
//! Only what the agent can see is judged. A policy that admits by
//! namespace labels or by address range it cannot always follow, and where
//! it cannot tell it does not stand in the way.

use crate::assemble::{self, Key};
use crate::cluster::Cluster;
use crate::config::Config;
use crate::labels::{self, Labels};
use k8s_openapi::api::core::v1::Pod;
use k8s_openapi::api::networking::v1::{NetworkPolicy, NetworkPolicyIngressRule};
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use std::collections::BTreeMap;
use std::net::IpAddr;

/// A workload the agent would try and cannot reach.
pub struct Closed {
    pub workload: Key,
    pub service: String,
    pub port: u16,
    /// The policies that select its pods and do not admit the agent
    pub policies: Vec<String>,
}

/// Whether a policy governs ingress to the pods it selects. It does unless
/// it lists its types and leaves Ingress out.
fn governs_ingress(policy: &NetworkPolicy) -> bool {
    let Some(spec) = policy.spec.as_ref() else {
        return false;
    };
    match spec.policy_types.as_ref() {
        Some(types) => types.iter().any(|kind| kind == "Ingress"),
        None => true,
    }
}

/// A policy with no pod selector selects every pod in its namespace, as one
/// with an empty selector does.
fn selects(policy: &NetworkPolicy, pod_labels: &Labels) -> bool {
    policy.spec.as_ref().is_some_and(|spec| {
        spec.pod_selector
            .as_ref()
            .is_none_or(|selector| labels::selected_by(selector, pod_labels))
    })
}

/// Whether an address is inside a range such as 10.0.0.0/8.
fn in_range(address: IpAddr, range: &str) -> Option<bool> {
    let (base, bits) = range.split_once('/')?;
    let bits: u32 = bits.parse().ok()?;
    match (address, base.parse::<IpAddr>().ok()?) {
        (IpAddr::V4(address), IpAddr::V4(base)) if bits <= 32 => {
            let mask = if bits == 0 { 0 } else { u32::MAX << (32 - bits) };
            Some(u32::from(address) & mask == u32::from(base) & mask)
        }
        (IpAddr::V6(address), IpAddr::V6(base)) if bits <= 128 => {
            let mask = if bits == 0 { 0 } else { u128::MAX << (128 - bits) };
            Some(u128::from(address) & mask == u128::from(base) & mask)
        }
        _ => Some(false),
    }
}

/// Whether a rule lets the agent in on a port. Yes, no, or cannot tell.
fn rule_admits(
    rule: &NetworkPolicyIngressRule,
    agent_labels: &Labels,
    agent_address: Option<IpAddr>,
    port: u16,
    port_name: Option<&str>,
) -> Option<bool> {
    // The ports first: a rule that names ports admits only on those.
    if let Some(ports) = rule.ports.as_ref().filter(|ports| !ports.is_empty()) {
        let on_port = ports.iter().any(|allowed| {
            if allowed.protocol.as_deref().unwrap_or("TCP") != "TCP" {
                return false;
            }
            match allowed.port.as_ref() {
                None => true,
                Some(IntOrString::Int(from)) => {
                    let from = *from as i64;
                    let to = allowed.end_port.map(|end| end as i64).unwrap_or(from);
                    (from..=to).contains(&(port as i64))
                }
                Some(IntOrString::String(name)) => port_name == Some(name.as_str()),
            }
        });
        if !on_port {
            return Some(false);
        }
    }

    // Then who from. No list at all means from anywhere.
    let Some(peers) = rule.from.as_ref().filter(|peers| !peers.is_empty()) else {
        return Some(true);
    };
    let mut unsure = false;
    for peer in peers {
        if let Some(block) = peer.ip_block.as_ref() {
            match agent_address.and_then(|address| in_range(address, &block.cidr)) {
                Some(true) => {
                    let excepted = block.except.iter().flatten().any(|range| {
                        agent_address.and_then(|address| in_range(address, range)) == Some(true)
                    });
                    if !excepted {
                        return Some(true);
                    }
                }
                Some(false) => {}
                None => unsure = true,
            }
            continue;
        }
        let pods_match = peer
            .pod_selector
            .as_ref()
            .is_none_or(|selector| labels::selected_by(selector, agent_labels));
        match peer.namespace_selector.as_ref() {
            // No namespace selector: pods in the policy's own namespace,
            // which is the agent's.
            None => {
                if pods_match {
                    return Some(true);
                }
            }
            // Every namespace
            Some(selector) if selector.match_labels.is_none() && selector.match_expressions.is_none() => {
                if pods_match {
                    return Some(true);
                }
            }
            // Namespaces by label. The agent cannot read its namespace's
            // labels, so it cannot say.
            Some(_) => {
                if pods_match {
                    unsure = true;
                }
            }
        }
    }
    if unsure { None } else { Some(false) }
}

/// The workloads the agent is about to try and is shut out of. Empty means
/// it is free to start.
pub fn closed_to_agent(cluster: &Cluster, config: &Config) -> Vec<Closed> {
    let policies: Vec<&NetworkPolicy> = cluster.network_policies.iter().filter(|p| governs_ingress(p)).collect();
    if policies.is_empty() {
        return Vec::new();
    }

    let agent_pod: Option<&Pod> = config.pod_name.as_deref().and_then(|name| {
        cluster
            .pods
            .iter()
            .find(|pod| pod.metadata.name.as_deref() == Some(name))
    });
    let no_labels = Labels::new();
    let agent_labels = agent_pod.map(|pod| assemble::labels_of(&pod.metadata)).unwrap_or(&no_labels);
    let agent_address: Option<IpAddr> = agent_pod
        .and_then(|pod| pod.status.as_ref()?.pod_ip.clone())
        .and_then(|address| address.parse().ok());

    let workload_of = assemble::workload_of_each_pod(cluster);
    let mut closed: BTreeMap<(Key, String, u16), Vec<String>> = BTreeMap::new();

    for probed in assemble::probed_services(cluster) {
        if config.do_not_probe.iter().any(|name| *name == probed.name) {
            continue;
        }
        let Some(spec) = probed.service.spec.as_ref() else {
            continue;
        };
        for pod in &probed.pods {
            let pod_labels = assemble::labels_of(&pod.metadata);
            // The agent does not try itself.
            if agent_pod.is_some_and(|agent| agent.metadata.name == pod.metadata.name) {
                continue;
            }
            let selecting: Vec<&&NetworkPolicy> = policies.iter().filter(|p| selects(p, pod_labels)).collect();
            // A pod no policy selects takes connections from anywhere.
            if selecting.is_empty() {
                continue;
            }
            for port in spec.ports.iter().flatten() {
                if port.protocol.as_deref().unwrap_or("TCP") != "TCP" {
                    continue;
                }
                let Some(target) = assemble::target_port(port, pod) else {
                    continue;
                };
                let target_name = match port.target_port.as_ref() {
                    Some(IntOrString::String(name)) => Some(name.as_str()),
                    _ => None,
                };
                let mut admitted = false;
                for policy in &selecting {
                    let rules = policy.spec.as_ref().and_then(|spec| spec.ingress.as_ref());
                    for rule in rules.into_iter().flatten() {
                        // Cannot tell counts as admitted: the agent only
                        // refuses to start over what it is sure of.
                        if rule_admits(rule, agent_labels, agent_address, target, target_name) != Some(false) {
                            admitted = true;
                        }
                    }
                }
                if admitted {
                    continue;
                }
                let Some(workload) = workload_of.get(pod.metadata.name.as_deref().unwrap_or_default()) else {
                    continue;
                };
                let names = selecting
                    .iter()
                    .filter_map(|policy| policy.metadata.name.clone())
                    .collect();
                let service_port = u16::try_from(port.port).unwrap_or(target);
                closed
                    .entry((workload.clone(), probed.name.clone(), service_port))
                    .or_insert(names);
            }
        }
    }

    closed
        .into_iter()
        .map(|((workload, service, port), policies)| Closed {
            workload,
            service,
            port,
            policies,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        let address: IpAddr = "10.1.2.3".parse().unwrap();
        assert_eq!(in_range(address, "10.0.0.0/8"), Some(true));
        assert_eq!(in_range(address, "10.1.2.0/24"), Some(true));
        assert_eq!(in_range(address, "10.1.3.0/24"), Some(false));
        assert_eq!(in_range(address, "0.0.0.0/0"), Some(true));
        assert_eq!(in_range(address, "fd00::/8"), Some(false));
        assert_eq!(in_range(address, "nonsense"), None);
    }
}
