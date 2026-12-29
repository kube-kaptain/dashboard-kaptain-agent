//! Disk use, which only a pod's own node knows.
//!
//! The cluster's api says what a pod uses of CPU and memory and nothing of
//! disk. The kubelet on each node does: for every pod on it, what its
//! ephemeral storage holds and what is used on each of its volumes. So the
//! agent asks each node that one of its pods is on, itself, for the node's
//! stats, and keeps what they say of its own namespace.
//!
//! It asks the kubelet directly, with its own token, which takes leave to
//! read nodes/stats and no more. Going by way of the cluster's api would
//! take nodes/proxy, which is leave to do anything a kubelet can.
//!
//! The kubelet's certificate is held to the cluster's own authority, and
//! there is no way to turn that off: the agent's token travels on the
//! connection. A node whose certificate does not stand up gives no disk
//! use, as does one that refuses or does not answer. The report goes all
//! the same, without disk use for that node's pods.

use anyhow::{Context, Result, bail};
use k8s_openapi::api::core::v1::Pod;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;
use tokio::time::Instant;

/// Where every kubelet listens.
const PORT: u16 = 10250;
/// How long one node may take to answer.
const TIMEOUT: Duration = Duration::from_secs(5);
/// How many nodes are asked at once. Each answer covers every pod on its
/// node and is held while it is read, so this is also how many are held.
const AT_ONCE: usize = 4;
/// How long all of it may take. Nodes not reached by then are left for the
/// next round, so that slow nodes cannot hold a report up.
const ALL_WITHIN: Duration = Duration::from_secs(20);
/// Where a pod finds its service account's token and the cluster's authority.
const SERVICE_ACCOUNT_DIR: &str = "/var/run/secrets/kubernetes.io/serviceaccount";

/// What one pod has on disk, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DiskUse {
    /// Its ephemeral storage: what its containers have written, their logs,
    /// and its scratch volumes.
    pub ephemeral: Option<u64>,
    /// The volumes of its volume claims, summed.
    pub volumes: Option<u64>,
}

/// A node's stats, as far as the agent reads them.
#[derive(Deserialize)]
struct Summary {
    #[serde(default)]
    pods: Vec<PodStats>,
}

#[derive(Deserialize)]
struct PodStats {
    #[serde(rename = "podRef")]
    pod: PodRef,
    #[serde(rename = "ephemeral-storage")]
    ephemeral_storage: Option<Used>,
    #[serde(default)]
    volume: Vec<VolumeStats>,
}

#[derive(Deserialize)]
struct PodRef {
    name: String,
    namespace: String,
}

#[derive(Deserialize)]
struct Used {
    #[serde(rename = "usedBytes")]
    used_bytes: Option<u64>,
}

#[derive(Deserialize)]
struct VolumeStats {
    #[serde(rename = "usedBytes")]
    used_bytes: Option<u64>,
    /// There for a volume that is a volume claim's, and for no other.
    #[serde(rename = "pvcRef")]
    claim: Option<serde::de::IgnoredAny>,
}

/// What a node's stats say of one namespace's pods, by pod name. A node
/// holds pods of every namespace, and the rest are passed over.
fn of_namespace(stats: &[u8], namespace: &str) -> Result<BTreeMap<String, DiskUse>> {
    let summary: Summary = serde_json::from_slice(stats).context("its stats could not be read")?;
    let mut found = BTreeMap::new();
    for pod in summary.pods {
        if pod.pod.namespace != namespace {
            continue;
        }
        let mut volumes: Option<u64> = None;
        for volume in pod.volume.iter().filter(|volume| volume.claim.is_some()) {
            if let Some(used) = volume.used_bytes {
                volumes = Some(volumes.unwrap_or(0) + used);
            }
        }
        let on_disk = DiskUse {
            ephemeral: pod.ephemeral_storage.and_then(|used| used.used_bytes),
            volumes,
        };
        if on_disk != DiskUse::default() {
            found.insert(pod.pod.name, on_disk);
        }
    }
    Ok(found)
}

/// Each node that one of these pods is on, with its address. A pod not yet
/// given a node has neither.
fn nodes_of(pods: &[Pod]) -> BTreeMap<String, IpAddr> {
    let mut nodes = BTreeMap::new();
    for pod in pods {
        let name = pod.spec.as_ref().and_then(|spec| spec.node_name.as_deref());
        let address = pod
            .status
            .as_ref()
            .and_then(|status| status.host_ip.as_deref())
            .and_then(|address| address.parse::<IpAddr>().ok());
        if let (Some(name), Some(address)) = (name, address) {
            nodes.insert(name.to_string(), address);
        }
    }
    nodes
}

/// The innermost cause of an error, which says what went wrong without the
/// address it went wrong at, so that many nodes failing one way say one thing.
fn cause(error: &dyn std::error::Error) -> String {
    let mut innermost = error;
    while let Some(source) = innermost.source() {
        innermost = source;
    }
    innermost.to_string()
}

/// Ask one node for its stats, and keep what they say of the namespace.
///
/// The node is asked for by name, at the address its pods give for it, and
/// its certificate has to be for that name. Failing that it is asked for by
/// the address, for a kubelet whose certificate names only that. Either way
/// the certificate has to be one the cluster's authority signed.
async fn ask(
    client: reqwest::Client,
    token: String,
    node: String,
    address: IpAddr,
    namespace: String,
    role: String,
) -> (String, Result<BTreeMap<String, DiskUse>, String>) {
    let by_name = format!("https://{node}:{PORT}/stats/summary");
    let by_address = format!("https://{}/stats/summary", SocketAddr::new(address, PORT));
    let mut failed = String::new();
    for url in [by_name, by_address] {
        let response = match client.get(&url).bearer_auth(&token).send().await {
            Ok(response) => response,
            Err(error) if error.is_timeout() => {
                return (node, Err(format!("no answer within {} seconds", TIMEOUT.as_secs())));
            }
            Err(error) => {
                failed = cause(&error);
                continue;
            }
        };
        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            let said = format!(
                "the node would not let the agent read its stats ({}): has ClusterRole {role} and its binding been applied?",
                status.as_u16()
            );
            return (node, Err(said));
        }
        if !status.is_success() {
            return (node, Err(format!("the node answered {}", status.as_u16())));
        }
        let read = match response.bytes().await {
            Ok(stats) => of_namespace(&stats, &namespace).map_err(|error| format!("{error:#}")),
            Err(error) => Err(cause(&error)),
        };
        return (node, read);
    }
    (node, Err(failed))
}

pub struct Kubelets {
    service_account: PathBuf,
    user_agent: String,
    /// The ClusterRole the agent's leave comes from, to name when refused.
    role: String,
    /// The connection, and the nodes it was made for. Each node's name is
    /// tied to its address there, so a new set of nodes takes a new one.
    client: Option<(BTreeMap<String, IpAddr>, reqwest::Client)>,
    /// What was last said about nodes that gave nothing.
    said: Vec<String>,
}

impl Kubelets {
    /// None where there is no service account to ask as, as when the agent
    /// is run outside a pod. The folder can be moved with
    /// DASHBOARD_AGENT_SERVICE_ACCOUNT_DIR.
    pub fn new(namespace: &str, version: &str) -> Option<Kubelets> {
        let service_account = match std::env::var("DASHBOARD_AGENT_SERVICE_ACCOUNT_DIR") {
            Ok(value) if !value.trim().is_empty() => PathBuf::from(value.trim()),
            _ => PathBuf::from(SERVICE_ACCOUNT_DIR),
        };
        if !(service_account.join("token").is_file() && service_account.join("ca.crt").is_file()) {
            return None;
        }
        Some(Kubelets {
            service_account,
            user_agent: format!("dashboard-kaptain-agent/{version}"),
            role: format!("{namespace}.dashboard-kaptain-agent"),
            client: None,
            said: Vec::new(),
        })
    }

    /// A connection that trusts the cluster's authority and nothing else,
    /// and finds each node at the address its pods give for it.
    fn connection(&self, nodes: &BTreeMap<String, IpAddr>) -> Result<reqwest::Client> {
        let authority_file = self.service_account.join("ca.crt");
        let pem = std::fs::read(&authority_file).with_context(|| format!("could not read {}", authority_file.display()))?;
        let mut roots = rustls::RootCertStore::empty();
        for certificate in CertificateDer::pem_slice_iter(&pem) {
            let certificate = certificate.context("the cluster's authority file holds something that is not a certificate")?;
            roots
                .add(certificate)
                .context("the cluster's authority file holds a certificate that cannot be used as one")?;
        }
        if roots.is_empty() {
            bail!("{} holds no certificate", authority_file.display());
        }
        let tls = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let mut builder = reqwest::Client::builder()
            .use_preconfigured_tls(tls)
            .timeout(TIMEOUT)
            .user_agent(&self.user_agent);
        for (name, address) in nodes {
            builder = builder.resolve(name, SocketAddr::new(*address, PORT));
        }
        builder.build().context("could not set up the connection to the nodes")
    }

    /// What each of these pods has on disk, by pod name, and anything worth
    /// saying about nodes that gave nothing. That is said when it changes
    /// and not every round.
    pub async fn read(&mut self, pods: &[Pod], namespace: &str) -> (BTreeMap<String, DiskUse>, Vec<String>) {
        let nodes = nodes_of(pods);
        let mut found = BTreeMap::new();
        // Why nodes gave nothing, with the nodes each reason goes for
        let mut wrong: BTreeMap<String, Vec<String>> = BTreeMap::new();

        match self.ask_all(&nodes, namespace).await {
            Ok(answers) => {
                for (node, answer) in answers {
                    match answer {
                        Ok(pods) => found.extend(pods),
                        Err(why) => wrong.entry(why).or_default().push(node),
                    }
                }
            }
            Err(error) => {
                wrong.insert(format!("{error:#}"), nodes.keys().cloned().collect());
            }
        }
        // Nodes answer in no fixed order. Said in one, the same trouble
        // reads the same from round to round and is said once.
        wrong.values_mut().for_each(|nodes| nodes.sort());

        let mut saying: Vec<String> = wrong
            .iter()
            .map(|(why, nodes)| {
                let named: Vec<&str> = nodes.iter().take(3).map(String::as_str).collect();
                format!(
                    "no disk use from {} node{} ({}{}): {why}",
                    nodes.len(),
                    if nodes.len() == 1 { "" } else { "s" },
                    named.join(", "),
                    if nodes.len() > named.len() { ", ..." } else { "" }
                )
            })
            .collect();
        if saying.is_empty() && !self.said.is_empty() {
            saying.push("disk use is being read from every node again".to_string());
        }
        let notes = if saying == self.said { Vec::new() } else { saying.clone() };
        // What stands is what is wrong now. Being well again is said once.
        self.said = if wrong.is_empty() { Vec::new() } else { saying };
        (found, notes)
    }

    /// Ask every node, a few at a time, until all have answered or the time
    /// for all of it is up.
    async fn ask_all(
        &mut self,
        nodes: &BTreeMap<String, IpAddr>,
        namespace: &str,
    ) -> Result<Vec<(String, Result<BTreeMap<String, DiskUse>, String>)>> {
        if nodes.is_empty() {
            return Ok(Vec::new());
        }
        if !matches!(&self.client, Some((made_for, _)) if made_for == nodes) {
            self.client = Some((nodes.clone(), self.connection(nodes)?));
        }
        let client = &self.client.as_ref().expect("the connection was made just above").1;
        // Read each round: a pod's token is replaced as it nears its end.
        let token_file = self.service_account.join("token");
        let token = std::fs::read_to_string(&token_file)
            .with_context(|| format!("could not read {}", token_file.display()))?
            .trim()
            .to_string();

        let started = Instant::now();
        let listed: Vec<(&String, &IpAddr)> = nodes.iter().collect();
        let mut answers = Vec::new();
        for some in listed.chunks(AT_ONCE) {
            if started.elapsed() >= ALL_WITHIN {
                for (node, _) in some {
                    answers.push((
                        (*node).clone(),
                        Err(format!("not asked: the others took {} seconds", ALL_WITHIN.as_secs())),
                    ));
                }
                continue;
            }
            let mut asking = tokio::task::JoinSet::new();
            for (node, address) in some {
                asking.spawn(ask(
                    client.clone(),
                    token.clone(),
                    (*node).clone(),
                    **address,
                    namespace.to_string(),
                    self.role.clone(),
                ));
            }
            while let Some(asked) = asking.join_next().await {
                answers.push(asked.context("asking a node stopped part way")?);
            }
        }
        Ok(answers)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_nodes_stats_give_the_disk_use_of_one_namespaces_pods() {
        let stats = include_bytes!("../fixtures/kubelet/stats-summary.json");
        let found = of_namespace(stats, "run-shop-test").unwrap();
        let read: Vec<(&str, Option<u64>, Option<u64>)> = found
            .iter()
            .map(|(pod, on_disk)| (pod.as_str(), on_disk.ephemeral, on_disk.volumes))
            .collect();
        assert_eq!(
            read,
            vec![
                // Two volume claims, summed. Its ConfigMap volume is not one.
                ("shop-search-0", Some(2_097_152), Some(4_294_967_296 + 1_048_576)),
                // No volume claim: nothing is said of volumes.
                ("shop-web-new-x2k8q", Some(31_457_280), None),
                // A claim whose use the node could not measure, and no
                // ephemeral storage figure, leaves the pod out altogether:
                // shop-unmeasured-0 is not here. Nor is the pod of another
                // namespace on the same node.
            ]
        );
    }

    #[test]
    fn stats_that_are_not_stats_are_an_error() {
        assert!(of_namespace(b"not json", "run-shop-test").is_err());
        // Stats with no pods in them are stats.
        assert!(of_namespace(b"{}", "run-shop-test").unwrap().is_empty());
    }

    #[test]
    fn the_nodes_asked_are_the_ones_the_pods_are_on() {
        let pod = |node: Option<&str>, address: Option<&str>| -> Pod {
            serde_json::from_value(serde_json::json!({
                "metadata": { "name": "a-pod" },
                "spec": { "containers": [], "nodeName": node },
                "status": { "hostIP": address }
            }))
            .unwrap()
        };
        let nodes = nodes_of(&[
            pod(Some("node-a"), Some("10.0.0.10")),
            pod(Some("node-a"), Some("10.0.0.10")),
            pod(Some("node-b"), Some("fd00::b")),
            // Not yet given a node, and one whose address is not known.
            pod(None, None),
            pod(Some("node-c"), None),
        ]);
        let listed: Vec<(String, String)> = nodes.iter().map(|(name, address)| (name.clone(), address.to_string())).collect();
        assert_eq!(
            listed,
            vec![
                ("node-a".to_string(), "10.0.0.10".to_string()),
                ("node-b".to_string(), "fd00::b".to_string()),
            ]
        );
    }
}
