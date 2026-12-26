/**
 * The feature rail: icons only, until the pointer (or keyboard focus) is on it.
 * Then it opens, names beside the icons, and the page slides aside. All of that
 * is CSS.
 */
export default function Sidebar({ items, activeView, onSelect }) {
    return (
        <nav className="app-sidebar" aria-label="Features">
            <div className="sidebar-panel">
                {items.map((item) => {
                    const Icon = item.icon;
                    return (
                        <button
                            key={item.id}
                            type="button"
                            className="sidebar-icon"
                            title={item.hint}
                            aria-label={item.label}
                            onClick={() => onSelect(item.id)}
                            data-active={activeView === item.id}
                            aria-current={activeView === item.id ? "page" : undefined}
                        >
                            <Icon size={20} />
                            <span className="sidebar-label">{item.label}</span>
                        </button>
                    );
                })}
            </div>
        </nav>
    );
}
