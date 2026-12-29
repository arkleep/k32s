mod api;
mod build;
mod client;
mod cluster;
mod flash;
mod manifest;
mod schedule;
mod server;
#[cfg(test)]
mod tests;

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};

use api::{NodeState, NodeView, WorkloadView};
use client::Client;

#[derive(Parser)]
#[command(about = "Runs workloads on ESP32 boards")]
struct Cli {
    #[arg(long, global = true, env = "K32S_SERVER", default_value = "127.0.0.1:6532", help = "Address of the k32s server")]
    server: String,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    #[command(about = "Run the control plane")]
    Server {
        #[arg(long, default_value_t = proto::PORT)]
        port: u16,
        #[arg(long, help = "Folder for the database [default: ~/.k32s]")]
        data: Option<PathBuf>,
    },
    #[command(about = "Build an ESP-IDF project as a trusted workload")]
    Build {
        #[arg(default_value = ".", help = "Folder of the ESP-IDF project")]
        project: PathBuf,
        #[arg(long, default_value = "agent", help = "Folder with the agent's source")]
        agent: PathBuf,
    },
    #[command(about = "Create or update workloads from a manifest")]
    Apply {
        #[arg(short, long)]
        file: PathBuf,
    },
    #[command(about = "List workloads or nodes")]
    Get { what: What },
    #[command(about = "Show a workload or node in detail")]
    Describe { name: String },
    #[command(about = "Print a workload's log")]
    Logs {
        name: String,
        #[arg(short, long, help = "Keep printing new lines")]
        follow: bool,
    },
    #[command(about = "Stop and remove a workload")]
    Delete { name: String },
    #[command(subcommand, about = "Set up or remove a node")]
    Node(NodeCommand),
}

#[derive(Subcommand)]
enum NodeCommand {
    #[command(about = "Install the agent and Wi-Fi settings over USB")]
    Flash {
        #[arg(long, default_value = "node.toml", help = "File with the Wi-Fi settings")]
        config: PathBuf,
        #[arg(long, default_value = "agent", help = "Folder with the agent's source")]
        agent: PathBuf,
        #[arg(long)]
        port: Option<String>,
    },
    #[command(about = "Remove a node that won't come back")]
    Forget { node: String },
}

#[derive(Clone, Copy, ValueEnum)]
enum What {
    #[value(alias = "workload")]
    Workloads,
    #[value(alias = "node")]
    Nodes,
}

fn table(rows: Vec<Vec<String>>) {
    let widths: Vec<usize> = (0..rows[0].len()).map(|c| rows.iter().map(|r| r[c].chars().count()).max().unwrap_or(0)).collect();
    for row in rows {
        let line: Vec<String> = row.iter().zip(&widths).map(|(cell, w)| format!("{cell:w$}")).collect();
        println!("{}", line.join("  ").trim_end());
    }
}
fn cells(row: &[&str]) -> Vec<String> {
    row.iter().map(|c| c.to_string()).collect()
}
fn dash(text: &str) -> &str {
    if text.is_empty() { "-" } else { text }
}

fn last_seen(node: &NodeView) -> String {
    node.silent_ms.map_or("before the server started".into(), |ms| format!("{}s ago", ms / 1000))
}

fn get_workloads(client: &Client) -> Result<()> {
    let mut rows = vec![cells(&["NAME", "KIND", "NODE", "STATUS", "RESTARTS", "CPU", "REASON"])];
    for WorkloadView { workload, instances } in client.workloads()? {
        for i in &instances {
            rows.push(vec![
                i.name(),
                format!("{:?}", workload.kind),
                dash(i.node.as_deref().unwrap_or("")).into(),
                format!("{:?}", i.phase),
                i.restarts.to_string(),
                format!("{}m", i.cpu),
                dash(&i.reason).into(),
            ]);
        }
    }
    table(rows);
    Ok(())
}

fn get_nodes(client: &Client) -> Result<()> {
    let mut rows = vec![cells(&["NAME", "STATUS", "CHIP", "WORKLOADS", "CPU", "MEMORY", "FLASH", "LAST SEEN"])];
    for n in client.nodes()? {
        let (cap, used) = (&n.status.capacity, &n.used);
        rows.push(vec![
            n.status.node.clone(),
            format!("{:?}", n.state),
            n.status.chip.clone(),
            format!("{}/{}", used.slots + used.trusted, cap.slots + n.status.allow_trusted as u32),
            format!("{}m/{}m", used.cpu, cap.cpu),
            format!("{}Ki/{}Ki", used.memory / 1024, cap.memory / 1024),
            format!("{}Ki/{}Ki", used.flash / 1024, cap.flash / 1024),
            last_seen(&n),
        ]);
    }
    table(rows);
    Ok(())
}

fn describe(client: &Client, name: &str) -> Result<()> {
    if let Some(WorkloadView { workload: w, instances }) = client.workloads()?.into_iter().find(|v| v.workload.name == name) {
        println!("Name:      {}\nKind:      {:?}\nReplicas:  {}\nRestart:   {:?}", w.name, w.kind, w.replicas, w.restart);
        println!("Image:     {} ({} KB)", &w.image[..12], w.size.div_ceil(1024));
        println!("Mode:      {}", format!("{:?}", w.mode).to_lowercase());
        println!("CPU:       {}m requested, {}m limit\nMemory:    {}Ki", w.cpu_request, w.cpu_limit, w.memory / 1024);
        if w.sram > 0 {
            println!("SRAM:      {}Ki", w.sram / 1024);
        }
        println!("GPIO:      {}\nArgument:  {}", if w.gpio.is_empty() { "none".into() } else { format!("{:?}", w.gpio) }, w.arg);
        for i in instances {
            println!("\n{}: {:?} on {}", i.name(), i.phase, i.node.as_deref().unwrap_or("no node"));
            println!("  Restarts: {}\n  CPU use:  {}m\n  Reason:   {}", i.restarts, i.cpu, dash(&i.reason));
        }
        return Ok(());
    }
    let node = client.nodes()?.into_iter().find(|n| n.status.node == name);
    let n = node.with_context(|| format!("no workload or node is called {name}"))?;
    println!("Name:       {}\nChip:       {}\nStatus:     {:?}", n.status.node, n.status.chip, n.state);
    if let Some(problem) = n.status.problem.as_ref().filter(|_| n.state != NodeState::Lost) {
        println!("Problem:    {problem}");
    }
    println!("Uptime:     {} s\nLast seen:  {}", n.status.uptime_ms / 1000, last_seen(&n));
    println!("Isolation:  protects against buggy workloads, not hostile ones");
    println!("Trusted:    {}", if n.status.allow_trusted { "allowed, and not isolated" } else { "not allowed" });
    println!("Agent:      {}", dash(&n.status.agent.map(String::from).unwrap_or_default()));
    println!("Workloads:");
    for i in client.workloads()?.into_iter().flat_map(|w| w.instances).filter(|i| i.node.as_deref() == Some(name)) {
        println!("  {} ({:?})", i.name(), i.phase);
    }
    Ok(())
}

fn logs(client: &Client, name: &str, follow: bool) -> Result<()> {
    let views = client.workloads()?;
    let exact = views.iter().any(|v| v.workload.name == name);
    let (workload, index) = match name.rsplit_once('-').and_then(|(w, i)| Some((w, i.parse().ok()?))) {
        Some((workload, index)) if !exact => (workload, index),
        _ => (name, 0),
    };
    let mut after = 0;
    loop {
        let logs = client.logs(workload, index, after, follow)?;
        after = logs.next;
        print!("{}", logs.text);
        std::io::stdout().flush()?;
        if !follow {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let client = Client::new(&cli.server);
    match cli.command {
        Command::Server { port, data } => {
            let home = || Ok::<_, anyhow::Error>(PathBuf::from(std::env::var_os("HOME").context("HOME isn't set")?).join(".k32s"));
            server::run(&data.map_or_else(home, Ok)?, port)
        }
        Command::Build { project, agent } => build::run(&project, &agent),
        Command::Apply { file } => {
            for parsed in manifest::load(&file)? {
                let applied = client.apply(&parsed.workload, parsed.elf)?;
                println!("{} {}", parsed.workload.name, format!("{applied:?}").to_lowercase());
            }
            Ok(())
        }
        Command::Get { what: What::Workloads } => get_workloads(&client),
        Command::Get { what: What::Nodes } => get_nodes(&client),
        Command::Describe { name } => describe(&client, &name),
        Command::Logs { name, follow } => logs(&client, &name, follow),
        Command::Delete { name } => {
            client.delete(&name)?;
            println!("{name} deleted");
            Ok(())
        }
        Command::Node(NodeCommand::Flash { config, agent, port }) => flash::run(&config, &agent, port),
        Command::Node(NodeCommand::Forget { node }) => {
            client.forget(&node)?;
            println!("{node} forgotten");
            Ok(())
        }
    }
}
