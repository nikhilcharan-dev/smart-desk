import { useRef, useEffect } from "react";
import { Edit2, Trash2, Archive, BoxSelect, FolderPlus, FilePlus, Download, Shield } from "lucide-react";

export default function FileContextMenu({ x, y, file, isRemote, onRename, onDelete, onZip, onUnzip, onCreate, onDownload, onPermissions, onClose }) {
    const menuRef = useRef(null);

    useEffect(() => {
        const handleClickOutside = (event) => {
            if (menuRef.current && !menuRef.current.contains(event.target)) {
                onClose();
            }
        };
        document.addEventListener("mousedown", handleClickOutside);
        return () => {
            document.removeEventListener("mousedown", handleClickOutside);
        };
    }, [onClose]);

    // Prevent menu from going off-screen
    const style = {
        top: y,
        left: x,
    };

    if (x > window.innerWidth - 180) style.left = x - 180;
    if (y > window.innerHeight - 200) style.top = y - 200;

    const isZip = file?.name?.endsWith('.zip');

    return (
        <div className="context-menu" ref={menuRef} style={style}>
            {!file && (
                <>
                    <button type="button" className="context-menu-item" onClick={() => onCreate('folder')}>
                        <FolderPlus size={14} /> New Folder
                    </button>
                    <button type="button" className="context-menu-item" onClick={() => onCreate('file')}>
                        <FilePlus size={14} /> New File
                    </button>
                </>
            )}

            {file && (
                <>
                    <button type="button" className="context-menu-item" onClick={() => onRename(file)}>
                        <Edit2 size={14} /> Rename
                    </button>

                    {isRemote && (
                        <button type="button" className="context-menu-item" onClick={() => onDownload(file)}>
                            <Download size={14} /> Download to Local
                        </button>
                    )}

                    <button type="button" className="context-menu-item" onClick={() => onZip(file)}>
                        <Archive size={14} /> Compress (Zip)
                    </button>

                    {isZip && (
                        <button type="button" className="context-menu-item" onClick={() => onUnzip(file)}>
                            <BoxSelect size={14} /> Extract Here
                        </button>
                    )}

                    {isRemote && (
                        <button type="button" className="context-menu-item" onClick={() => onPermissions(file)}>
                            <Shield size={14} /> Permissions
                        </button>
                    )}

                    <div className="context-menu-divisor"></div>

                    <button type="button" className="context-menu-item danger" onClick={() => onDelete(file)}>
                        <Trash2 size={14} /> Delete
                    </button>
                </>
            )}
        </div>
    );
}
