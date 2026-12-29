//! dashboard-kaptain-agent
//!
//! Runs once in each environment. Every sample period it reads its own
//! namespace, sets what it finds against what the environment declares, and
//! pushes the result to the dashboard's api. It reports facts and leaves the
//! judging to the api.

mod assemble;
mod cluster;
mod config;
mod declared;
mod health;
mod kubelet;
mod labels;
mod policy;
mod probe;
mod push;
mod quantity;
mod report;

use anyhow::{Context, Result};
use std::time::Duration;

/// The time now, to the second, as a report and a log line carry it.
fn now() -> String {
    jiff::Timestamp::now().strftime("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn say(message: &str) {
    println!("{} {message}", now());
}

fn main() {
    if let Err(error) = start() {
        // The whole chain of causes, on one line
        say(&format!("STOPPED: {error:#}"));
        std::process::exit(1);
    }
}

/// Read the configuration, then run on as many threads as it asks for. The
/// agent waits far more than it works, so one thread does everything in
/// turn, and more would mostly stand idle.
fn start() -> Result<()> {
    let config = config::Config::load().context("the agent's configuration is not usable")?;
    let mut runtime = if config.worker_threads == 1 {
        tokio::runtime::Builder::new_current_thread()
    } else {
        let mut several = tokio::runtime::Builder::new_multi_thread();
        several.worker_threads(config.worker_threads);
        several
    };
    let runtime = runtime.enable_all().build().context("could not start the agent's threads")?;
    runtime.block_on(run(config))
}

async fn run(config: config::Config) -> Result<()> {
    // One crypto provider for everything that speaks TLS.
    rustls::crypto::ring::default_provider()
        .install_default()
        .map_err(|_| anyhow::anyhow!("a crypto provider was already installed"))?;

    say(&format!(
        "dashboard-kaptain-agent {} in {}, reporting every {}s, on {} thread{}",
        config.version,
        config.namespace,
        config.sample_period_seconds,
        config.worker_threads,
        if config.worker_threads == 1 { "" } else { "s" }
    ));

    let health = health::Health::new(config.sample_period_seconds);
    {
        let health = health.clone();
        let port = config.health_port;
        tokio::spawn(async move {
            if let Err(error) = health::serve(health, port).await {
                say(&format!("STOPPED: the probe listener failed: {error:#}"));
                std::process::exit(1);
            }
        });
    }

    let client = kube::Client::try_default()
        .await
        .context("could not set up the connection to the cluster")?;
    let pusher = push::Pusher::new(&config)?;
    say(&format!("reports go to {}", pusher.url()));

    // Before anything is tried: is a network policy in the way? A dropped
    // connection would look like a workload that does not answer, so the
    // agent finds out first and does not start if one is.
    // What has been read of the declaration is kept between readings: a
    // part of it never changes, so each is read once.
    let mut kept = cluster::DeclarationKept::default();
    // Disk use comes from each pod's own node, asked as the agent's service
    // account. Outside a pod there is none to ask as.
    let mut kubelets = kubelet::Kubelets::new(&config.namespace, &config.version);
    if kubelets.is_none() {
        say("no service account here to ask the nodes as: disk use is left out");
    }
    let first = cluster::read(&client, &config.namespace, &mut kept, &mut kubelets)
        .await
        .context("could not read the namespace")?;
    let closed = policy::closed_to_agent(&first, &config);
    if !closed.is_empty() {
        for entry in &closed {
            say(&format!(
                "{} {} is closed to the agent: Service {} port {}, behind NetworkPolicy {}",
                entry.workload.0,
                entry.workload.1,
                entry.service,
                entry.port,
                entry.policies.join(", ")
            ));
        }
        anyhow::bail!(
            "{} workload(s) take no connection from the agent because of a NetworkPolicy. \
             List dashboard-kaptain-agent-with-network-policy-product in the environment's contents \
             in place of dashboard-kaptain-agent, or name the Service in the agent's do-not-probe list",
            closed.len()
        );
    }
    health.started();
    health.ready();

    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .context("could not listen for the signal to stop")?;
    let mut ticks = tokio::time::interval(Duration::from_secs(config.sample_period_seconds));
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut earlier = Some(first);

    loop {
        tokio::select! {
            _ = terminate.recv() => {
                say("asked to stop");
                return Ok(());
            }
            _ = ticks.tick() => {}
        }
        health.beat();

        // The first round reports what the startup check already read.
        let read = match earlier.take() {
            Some(cluster) => Ok(cluster),
            None => cluster::read(&client, &config.namespace, &mut kept, &mut kubelets).await,
        };
        let cluster = match read {
            Ok(cluster) => cluster,
            // A declaration of a version this agent was not written for is
            // not something to try again. The agent stops, and keeps
            // stopping, until it or the environment's build is brought into
            // step: that is how whoever runs it finds out.
            Err(error) if declared::is_unknown_version(&error) => return Err(error),
            Err(error) => {
                say(&format!("could not read the namespace, will try again: {error:#}"));
                continue;
            }
        };
        if let Some(note) = &cluster.declaration_note {
            say(note);
        }
        for note in &cluster.disk_notes {
            say(note);
        }

        let report = match assemble::report(&cluster, &config, now()).await {
            Ok(report) => report,
            Err(error) if declared::is_unknown_version(&error) => return Err(error),
            Err(error) => {
                say(&format!("nothing to report, will try again: {error:#}"));
                continue;
            }
        };

        let declared: usize = report.units.iter().map(|unit| unit.workloads.len()).sum();
        let missing: usize = report
            .units
            .iter()
            .flat_map(|unit| unit.workloads.iter())
            .filter(|workload| !workload.found)
            .count();
        match pusher.push(&report).await {
            Ok(()) => say(&format!(
                "reported: {declared} declared ({missing} missing), {} not declared",
                report.orphans.len()
            )),
            Err(error) => say(&format!("could not report, will try again: {error:#}")),
        }
    }
}
