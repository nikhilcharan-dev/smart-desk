import React, { useState, useEffect } from 'react';
import { listen } from '@tauri-apps/api/event';
import { invoke } from '@tauri-apps/api/core';
import Modal from './Modal';

// Trust-on-first-use prompt for an unrecognized SSH host key. The backend
// blocks the connection thread on `host-key-verify` until the user answers via
// `resolve_host_key_response`. A rejected/closed prompt refuses the connection.
//
// Built on the shared Modal and its stylesheet: this project has no Tailwind,
// so utility classes here style nothing and the prompt never became visible.
const HostKeyModal = () => {
    const [request, setRequest] = useState(null);
    const [error, setError] = useState('');
    const [busy, setBusy] = useState(false);

    useEffect(() => {
        const unlisten = listen('host-key-verify', (event) => {
            const { session_id, host, port, fingerprint, key_type, known_types } = event.payload;
            setRequest({ session_id, host, port, fingerprint, key_type, known_types: known_types || [] });
            setError('');
            setBusy(false);
        });
        return () => { unlisten.then(u => u()); };
    }, []);

    const respond = async (accepted) => {
        if (!request || busy) return;
        setBusy(true);
        try {
            await invoke('resolve_host_key_response', {
                sessionId: request.session_id,
                accepted,
            });
            setRequest(null);
        } catch (err) {
            setError(err.toString());
            setBusy(false);
        }
    };

    if (!request) return null;

    const isNewKeyType = request.known_types.length > 0;
    const address = `${request.host}:${request.port}`;

    return (
        <Modal
            isOpen
            type="custom"
            title={isNewKeyType ? 'New host key' : 'Unrecognized server'}
            // Only an explicit answer closes this: a stray click must not decide
            // whether to trust a server.
            onCancel={() => {}}
            actions={[
                { label: 'Reject', className: 'secondary', onClick: () => respond(false) },
                { label: 'Trust & connect', className: 'primary', onClick: () => respond(true) },
            ]}
        >
            {isNewKeyType ? (
                <p className="hostkey-text">
                    {address} is already trusted with a {request.known_types.join(', ')} key,
                    but is now presenting a {request.key_type} key. A server can hold several
                    host keys. Check this one against the server before trusting it: accepting
                    a wrong key exposes this session to interception.
                </p>
            ) : (
                <p className="hostkey-text">
                    You're connecting to {address} for the first time. Confirm its fingerprint
                    matches the server you expect: accepting a wrong key exposes this session
                    to interception.
                </p>
            )}

            <div className="hostkey-label">{request.key_type} fingerprint</div>
            <code className="hostkey-fingerprint">{request.fingerprint}</code>

            {error && <div className="hostkey-error">{error}</div>}
        </Modal>
    );
};

export default HostKeyModal;
