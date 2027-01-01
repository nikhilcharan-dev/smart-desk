import { useState, useEffect, useRef, useMemo } from 'react';
import {
    LayoutDashboard, FolderOpen, Terminal, Monitor,
    Settings, LogOut, Cpu, Network, ScrollText, Code2, Command,
    Box, Shield, PackageOpen, ShieldCheck, ArrowRightLeft, Zap, BookOpen, KeyRound, ServerCog, Rocket } from 'lucide-react';
import { VAULT_SHORTCUT } from '../../utils/shortcuts';
import './CommandPalette.css';

const ACTIONS = [
    // Navigation
    { id: 'nav-dashboard', name: 'System Monitor', desc: 'CPU, memory, disk and network dashboard', icon: LayoutDashboard, group: 'Navigate', action: 'setView', value: 'dashboard' },
    { id: 'nav-files', name: 'File Explorer', desc: 'Browse local & remote files', icon: FolderOpen, group: 'Navigate', action: 'setView', value: 'files' },
    { id: 'nav-terminal', name: 'Smart Terminal', desc: 'AI-powered terminal', icon: Terminal, group: 'Navigate', action: 'setView', value: 'terminal' },
    { id: 'nav-termhub', name: 'TermHub', desc: 'Multi-server terminals', icon: Monitor, group: 'Navigate', action: 'setView', value: 'termhub' },
    { id: 'nav-vault', name: 'Secrets Vault', desc: 'Secure credential storage & quick copy', icon: KeyRound, group: 'Navigate', action: 'setView', value: 'vault', keywords: 'vault secret password api key credentials' },
    { id: 'nav-processes', name: 'Process Manager', desc: 'View & kill remote processes', icon: Cpu, group: 'Navigate', action: 'setView', value: 'processes' },
    { id: 'nav-services', name: 'Service Manager', desc: 'Start, stop & enable services, with their logs', icon: ServerCog, group: 'Navigate', action: 'setView', value: 'services', keywords: 'systemd systemctl launchctl journalctl daemon unit windows services' },
    { id: 'nav-ports', name: 'Port Scanner', desc: 'Discover open ports', icon: Network, group: 'Navigate', action: 'setView', value: 'ports' },
    { id: 'nav-logs', name: 'Log Viewer', desc: 'Stream logs with tail -f', icon: ScrollText, group: 'Navigate', action: 'setView', value: 'logs' },
    { id: 'nav-snippets', name: 'Snippets', desc: 'Saved command snippets', icon: Code2, group: 'Navigate', action: 'setView', value: 'snippets' },
    { id: 'nav-deployments', name: 'Deployments', desc: 'Deploy and control MERN apps on the server', icon: Rocket, group: 'Navigate', action: 'setView', value: 'deployments', keywords: 'deploy mern pm2 nginx vercel render env app' },
    { id: 'nav-docker', name: 'Docker Manager', desc: 'Containers, compose stacks & logs', icon: Box, group: 'Navigate', action: 'setView', value: 'docker' },
    { id: 'nav-tunnels', name: 'SSH Tunnels', desc: 'Port forwards (-L) & SOCKS proxy (-D)', icon: ArrowRightLeft, group: 'Navigate', action: 'setView', value: 'tunnels' },
    { id: 'nav-fleet', name: 'Fleet Runner', desc: 'Run commands across multiple servers', icon: Zap, group: 'Navigate', action: 'setView', value: 'fleet', keywords: 'cluster ssh parallel orchestration multi' },
    { id: 'nav-playbooks', name: 'Playbook Runner', desc: 'Ansible playbooks & Terraform plans', icon: BookOpen, group: 'Navigate', action: 'setView', value: 'playbooks', keywords: 'iac infrastructure ansible terraform' },
    { id: 'nav-ufw', name: 'Firewall', desc: 'Manage firewall rules', icon: Shield, group: 'Navigate', action: 'setView', value: 'ufw' },
    { id: 'nav-apt', name: 'System Updates', desc: 'Package upgrades (apt/yum/pacman)', icon: PackageOpen, group: 'Navigate', action: 'setView', value: 'apt' },
    { id: 'nav-permissions', name: 'Access Control', desc: 'File permissions & user access', icon: ShieldCheck, group: 'Navigate', action: 'setView', value: 'permissions' },
    { id: 'nav-settings', name: 'Settings', desc: 'Configure app, AI & sidebar', icon: Settings, group: 'Navigate', action: 'setView', value: 'settings' },
    // Actions
    { id: 'act-split-terminal', name: 'Split Terminal (Alt+T)', desc: 'Open parallel terminal session to same VM', icon: Terminal, group: 'Actions', action: 'openSplitTerminal', keywords: 'split terminal parallel add new window bash ssh' },
    { id: 'act-quick-vault', name: `Quick Secrets Vault (${VAULT_SHORTCUT})`, desc: 'Open spotlight quick-copy flyout', icon: KeyRound, group: 'Actions', action: 'openQuickVault', keywords: 'vault secret password copy' },
    { id: 'act-disconnect', name: 'Disconnect', desc: 'Close SSH session', icon: LogOut, group: 'Actions', action: 'disconnect' },
];

export default function CommandPalette({ isOpen, onClose, onAction }) {
    const [query, setQuery] = useState('');
    const [activeIndex, setActiveIndex] = useState(0);
    const inputRef = useRef(null);
    const listRef = useRef(null);

    useEffect(() => {
        if (isOpen) {
            setQuery('');
            setActiveIndex(0);
            setTimeout(() => inputRef.current?.focus(), 50);
        }
    }, [isOpen]);

    const filtered = useMemo(() => {
        if (!query.trim()) return ACTIONS;
        const q = query.toLowerCase();
        return ACTIONS.filter(a =>
            a.name.toLowerCase().includes(q) ||
            a.desc.toLowerCase().includes(q) ||
            a.group.toLowerCase().includes(q) ||
            (a.keywords && a.keywords.toLowerCase().includes(q))
        );
    }, [query]);

    // Group filtered items
    const grouped = useMemo(() => {
        const groups = {};
        filtered.forEach(item => {
            if (!groups[item.group]) groups[item.group] = [];
            groups[item.group].push(item);
        });
        return groups;
    }, [filtered]);

    const flatItems = filtered;

    useEffect(() => {
        if (activeIndex >= flatItems.length) setActiveIndex(Math.max(0, flatItems.length - 1));
    }, [flatItems.length, activeIndex]);

    // Scroll active item into view
    useEffect(() => {
        const activeEl = listRef.current?.querySelector('.cmd-item.active');
        if (activeEl) activeEl.scrollIntoView({ block: 'nearest' });
    }, [activeIndex]);

    const executeItem = (item) => {
        onClose();
        if (item.action === 'setView') {
            onAction('setView', item.value);
        } else if (item.action === 'disconnect') {
            onAction('disconnect');
        } else if (item.action === 'openQuickVault') {
            onAction('openQuickVault');
        }
    };

    const handleKeyDown = (e) => {
        switch (e.key) {
            case 'ArrowDown':
                e.preventDefault();
                setActiveIndex(prev => Math.min(prev + 1, flatItems.length - 1));
                break;
            case 'ArrowUp':
                e.preventDefault();
                setActiveIndex(prev => Math.max(prev - 1, 0));
                break;
            case 'Enter':
                e.preventDefault();
                if (flatItems[activeIndex]) executeItem(flatItems[activeIndex]);
                break;
            case 'Escape':
                e.preventDefault();
                onClose();
                break;
            default:
                break;
        }
    };

    if (!isOpen) return null;

    let itemIdx = 0;

    return (
        <div className="cmd-palette-overlay" onClick={onClose}>
            <div className="cmd-palette" onClick={e => e.stopPropagation()} onKeyDown={handleKeyDown}>
                <div className="cmd-search-bar">
                    <Command size={18} />
                    <input
                        ref={inputRef}
                        className="cmd-search-input"
                        placeholder="Type a command or search..."
                        value={query}
                        onChange={e => { setQuery(e.target.value); setActiveIndex(0); }}
                        autoFocus
                    />
                    <span className="cmd-kbd">ESC</span>
                </div>

                <div className="cmd-results" ref={listRef}>
                    {flatItems.length === 0 && (
                        <div className="cmd-empty">No results for "{query}"</div>
                    )}

                    {Object.entries(grouped).map(([group, items]) => (
                        <div key={group}>
                            <div className="cmd-group-label">{group}</div>
                            {items.map(item => {
                                const thisIdx = itemIdx++;
                                const Icon = item.icon;
                                return (
                                    <div
                                        key={item.id}
                                        className={`cmd-item ${thisIdx === activeIndex ? 'active' : ''}`}
                                        onClick={() => executeItem(item)}
                                        onMouseEnter={() => setActiveIndex(thisIdx)}
                                    >
                                        <div className="cmd-item-icon"><Icon size={16} /></div>
                                        <div className="cmd-item-text">
                                            <span className="cmd-item-name">{item.name}</span>
                                            <span className="cmd-item-desc">{item.desc}</span>
                                        </div>
                                    </div>
                                );
                            })}
                        </div>
                    ))}
                </div>

                <div className="cmd-footer">
                    <span className="cmd-footer-hint"><kbd>↑↓</kbd> Navigate</span>
                    <span className="cmd-footer-hint"><kbd>↵</kbd> Select</span>
                    <span className="cmd-footer-hint"><kbd>Esc</kbd> Close</span>
                </div>
            </div>
        </div>
    );
}
