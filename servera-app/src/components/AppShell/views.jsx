import { lazy, memo } from "react";

import { MAIN_SESSION_ID } from "../../utils/terminal";
import FileExplorerLayoutView from "../FileExplorer/FileExplorerLayout";
import DashboardView from "../Dashboard/Dashboard";
import SmartTerminalView from "../SmartTerminal/SmartTerminal";
import PermissionModal from "../FileExplorer/PermissionModal";

// Views stay mounted once opened, so without `memo` anything that changes in
// App (a panel being dragged, a tab switch) would re-render every one of them.
// Pass them stable props: an inline function defeats it.
const lazyView = (load) => lazy(() => load().then((m) => ({ default: memo(m.default) })));
const Dashboard = memo(DashboardView);
const FileExplorerLayout = memo(FileExplorerLayoutView);
const SmartTerminal = memo(SmartTerminalView);

const TermHub = lazyView(() => import("../TermHub/TermHub"));
const SettingsHub = lazyView(() => import("../Settings/SettingsHub"));
const ProcessManager = lazyView(() => import("../ProcessManager/ProcessManager"));
const ServiceManager = lazyView(() => import("../ServiceManager/ServiceManager"));
const PortScanner = lazyView(() => import("../PortScanner/PortScanner"));
const Snippets = lazyView(() => import("../Snippets/Snippets"));
const LogViewer = lazyView(() => import("../LogViewer/LogViewer"));
const DockerManager = lazyView(() => import("../DockerManager/DockerManager"));
const Deployments = lazyView(() => import("../Deployments/Deployments"));
const FirewallManager = lazyView(() => import("../FirewallManager/FirewallManager"));
const PackageManager = lazyView(() => import("../PackageManager/PackageManager"));
const TunnelManager = lazyView(() => import("../TunnelManager/TunnelManager"));
const FleetRunner = lazyView(() => import("../FleetRunner/FleetRunner"));
const PlaybookRunner = lazyView(() => import("../PlaybookRunner/PlaybookRunner"));
const CloudBrowser = lazyView(() => import("../CloudBrowser/CloudBrowser"));
const VaultManager = lazyView(() => import("../Vault/VaultManager"));

const FULL = { height: "100%", width: "100%" };
// The terminal view shares the space with the drawer.
const FLEXIBLE = { flex: "1 1 0", minHeight: 0, minWidth: 0 };

/**
 * Every view, by sidebar id. `render` gets what ViewHost was given, and
 * `active` for the ones that stop polling while hidden.
 */
export const VIEWS = [
    { id: "dashboard", render: (p) => <Dashboard user={p.connection.user} ip={p.connection.ip} profileName={p.connection.profileName} active={p.active} /> },
    { id: "files", render: (p) => <FileExplorerLayout profileId={p.connection.profileId} /> },
    // Never gated on visibility: the shell stays live for the whole session so
    // running work is never interrupted by a tab switch.
    { id: "terminal", style: FLEXIBLE, render: (p) => <SmartTerminal xtermRef={p.xtermRef} onClose={p.closeOpsPilot} layout={p.smartLayout} onOpenCloudBrowser={p.openCloudBrowser} /> },
    { id: "cloudbrowser", render: (p) => <CloudBrowser active={p.active} url={p.cloudBrowserUrl} onClose={p.closeCloudBrowser} onCreateTunnel={p.showTunnels} /> },
    { id: "termhub", render: () => <TermHub /> },
    { id: "deployments", render: (p) => <Deployments active={p.active} onOpenPort={p.forwardPort} /> },
    { id: "processes", render: (p) => <ProcessManager active={p.active} /> },
    { id: "services", render: (p) => <ServiceManager active={p.active} /> },
    { id: "ports", render: () => <PortScanner /> },
    { id: "logs", render: (p) => <LogViewer active={p.active} /> },
    { id: "snippets", render: () => <Snippets /> },
    { id: "vault", render: () => <VaultManager /> },
    { id: "docker", render: (p) => <DockerManager active={p.active} onOpenTerminal={p.openTerminalPane} /> },
    { id: "tunnels", render: (p) => <TunnelManager onOpenCloudBrowser={p.openCloudBrowser} /> },
    { id: "fleet", render: () => <FleetRunner /> },
    { id: "playbooks", render: () => <PlaybookRunner /> },
    { id: "ufw", render: () => <FirewallManager /> },
    { id: "apt", render: () => <PackageManager /> },
    { id: "permissions", render: (p) => <PermissionModal isOpen={p.active} sessionId={MAIN_SESSION_ID} onClose={p.showSystemMonitor} /> },
    { id: "settings", render: (p) => <SettingsHub sidebarItems={p.sidebarItems} setSidebarItems={p.setSidebarItems} active={p.active} /> },
].map((view) => ({ style: FULL, ...view }));
