import {
    LayoutDashboard, FolderOpen, Terminal as TerminalIcon, Monitor,
    Cpu, Network, ScrollText, Code2, Box, Shield, PackageOpen, ShieldCheck,
    ArrowRightLeft, Zap, BookOpen, Cloud, KeyRound, ServerCog, Rocket
} from "lucide-react";

export const SIDEBAR_GROUPS = [
    { id: 'workspace', label: 'Workspace' },
    { id: 'server', label: 'Server' },
    { id: 'network', label: 'Network and access' },
    { id: 'automation', label: 'Automation' },
];

// In the order the sidebar shows them. `hint` says what the feature is for, on hover.
export const DEFAULT_SIDEBAR_ITEMS = [
    { id: 'dashboard', group: 'workspace', label: 'System Monitor', icon: LayoutDashboard,
      hint: 'CPU, memory, disk and network, live' },
    { id: 'files', group: 'workspace', label: 'File Explorer', icon: FolderOpen,
      hint: 'Browse, edit and transfer files' },
    { id: 'terminal', group: 'workspace', label: 'Smart Terminal', icon: TerminalIcon,
      hint: 'A shell on this server, with split panes' },
    { id: 'termhub', group: 'workspace', label: 'TermHub', icon: Monitor,
      hint: 'Terminals for several servers side by side' },
    { id: 'processes', group: 'server', label: 'Process Manager', icon: Cpu,
      hint: 'See and stop running processes' },
    { id: 'services', group: 'server', label: 'Service Manager', icon: ServerCog,
      hint: 'Start, stop and restart system services' },
    { id: 'logs', group: 'server', label: 'Log Viewer', icon: ScrollText,
      hint: 'Follow and search log files' },
    { id: 'docker', group: 'server', label: 'Docker Manager', icon: Box,
      hint: 'Containers, stats and Compose stacks' },
    { id: 'deployments', group: 'server', label: 'Deployments', icon: Rocket,
      hint: 'Deploy apps from git and manage them' },
    { id: 'apt', group: 'server', label: 'System Updates', icon: PackageOpen,
      hint: 'Install package and security updates' },
    { id: 'ports', group: 'network', label: 'Port Scanner', icon: Network,
      hint: 'See what is listening on each port' },
    { id: 'ufw', group: 'network', label: 'Firewall', icon: Shield,
      hint: 'Allow or block ports' },
    { id: 'tunnels', group: 'network', label: 'SSH Tunnels', icon: ArrowRightLeft,
      hint: 'Forward ports over SSH' },
    { id: 'cloudbrowser', group: 'network', label: 'Cloud Browser', icon: Cloud,
      hint: 'Open web apps running on the server' },
    { id: 'permissions', group: 'network', label: 'Access Control', icon: ShieldCheck,
      hint: 'Who can read, change and run files' },
    { id: 'vault', group: 'network', label: 'Secrets Vault', icon: KeyRound,
      hint: 'Saved passwords, keys and tokens' },
    { id: 'fleet', group: 'automation', label: 'Fleet Runner', icon: Zap,
      hint: 'Run one command on many servers' },
    { id: 'playbooks', group: 'automation', label: 'Playbook Runner', icon: BookOpen,
      hint: 'Run Ansible playbooks and Terraform plans' },
    { id: 'snippets', group: 'automation', label: 'Snippets', icon: Code2,
      hint: 'Saved commands, ready to run' },
];
