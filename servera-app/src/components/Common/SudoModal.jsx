import { useState, useEffect } from 'react';
import { listen } from '@tauri-apps/api/event';
import { invoke } from '@tauri-apps/api/core';
import Modal from './Modal';
import './SudoModal.css';

// The dialog behind the backend's sudo gate (src-tauri/src/sudo_gate.rs). The
// backend suspends a privileged command on `sudo-request` until this answers
// through `resolve_sudo_request`; closing it any way other than "Run" means the
// command is not run. Requests queue, since two panels can ask at once.
const SudoModal = () => {
    const [queue, setQueue] = useState([]);
    const [password, setPassword] = useState('');
    const [remember, setRemember] = useState(false);

    useEffect(() => {
        const unlisten = listen('sudo-request', (event) => {
            setQueue(prev => [...prev, event.payload]);
        });
        return () => { unlisten.then(u => u()); };
    }, []);

    const request = queue[0];
    if (!request) return null;

    const { confirm, needs_password: needsPassword, wrong_password: wrong } = request;

    const respond = async (approved) => {
        if (approved && needsPassword && !password) return;
        const answer = {
            requestId: request.request_id,
            approved,
            password: approved && needsPassword ? password : null,
            remember: approved && needsPassword && remember,
        };
        setPassword('');
        setRemember(false);
        setQueue(prev => prev.slice(1));
        try {
            await invoke('resolve_sudo_request', answer);
        } catch (err) {
            // Unanswered requests time out on the backend and do not run.
            console.error('Could not answer the sudo request:', err);
        }
    };

    return (
        <div className="sudo-layer">
            <Modal
                isOpen
                type="custom"
                title={!confirm ? 'Sudo password required' : request.as_root === false ? 'Go ahead?' : 'Run as root?'}
                // A stray click outside must not decide either way.
                onCancel={() => {}}
                onConfirm={() => respond(true)}
                actions={[
                    { label: 'Cancel', className: 'secondary', onClick: () => respond(false) },
                    { label: confirm ? 'Run' : 'Continue', className: 'primary', onClick: () => respond(true) },
                ]}
            >
                <p className="sudo-text">
                    On <strong>{request.host}</strong>
                    {request.label ? <>: {request.label}</> : null}
                </p>
                <code className="sudo-command">{request.command}</code>

                {needsPassword && (
                    <>
                        <label className="sudo-label" htmlFor="sudo-password">Sudo password</label>
                        <input
                            // Remounts per request, so it takes focus each time.
                            key={request.request_id}
                            id="sudo-password"
                            className="modal-input"
                            type="password"
                            autoFocus
                            autoComplete="off"
                            value={password}
                            onChange={e => setPassword(e.target.value)}
                        />
                        {request.can_remember && (
                            <label className="sudo-remember">
                                <input type="checkbox" checked={remember} onChange={e => setRemember(e.target.checked)} />
                                Remember on this profile (OS keyring)
                            </label>
                        )}
                        {!request.can_remember && (
                            <p className="sudo-note">Kept in memory until you disconnect.</p>
                        )}
                    </>
                )}
                {wrong && <div className="sudo-error">That password was not accepted. Try again.</div>}
                {queue.length > 1 && <p className="sudo-note">{queue.length - 1} more waiting</p>}
            </Modal>
        </div>
    );
};

export default SudoModal;
