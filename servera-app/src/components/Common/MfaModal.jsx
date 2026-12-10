import React, { useState, useEffect } from 'react';
import { listen } from '@tauri-apps/api/event';
import { invoke } from '@tauri-apps/api/core';
import Modal from './Modal';

// Keyboard-interactive / MFA prompt raised mid-handshake by the backend.
//
// Built on the shared Modal and its stylesheet: this project has no Tailwind,
// so utility classes here style nothing and the prompt never became visible.
const MfaModal = () => {
    const [activeMfa, setActiveMfa] = useState(null);
    const [responses, setResponses] = useState([]);
    const [error, setError] = useState('');

    useEffect(() => {
        const unlisten = listen('mfa-requested', (event) => {
            const { session_id, name, instruction, prompts } = event.payload;
            setActiveMfa({ session_id, name, instruction, prompts });
            setResponses(new Array(prompts.length).fill(''));
            setError('');
        });

        return () => {
            unlisten.then(u => u());
        };
    }, []);

    const handleChange = (index, value) => {
        const newResponses = [...responses];
        newResponses[index] = value;
        setResponses(newResponses);
    };

    const submit = async () => {
        if (responses.some(r => r === '')) {
            setError('Fill in every field.');
            return;
        }
        try {
            const success = await invoke('resolve_mfa_response', {
                sessionId: activeMfa.session_id,
                responses,
            });
            if (success) {
                setActiveMfa(null);
            } else {
                setError('Failed to send response to backend.');
            }
        } catch (err) {
            setError(err.toString());
        }
    };

    if (!activeMfa) return null;

    return (
        <Modal
            isOpen
            type="custom"
            title={activeMfa.name || 'Security verification'}
            // Only the buttons close this, so a stray click can't lose a half-typed code.
            onCancel={() => {}}
            onConfirm={submit}
            actions={[
                { label: 'Cancel', className: 'secondary', onClick: () => setActiveMfa(null) },
                { label: 'Verify', className: 'primary', onClick: submit },
            ]}
        >
            <p className="mfa-instruction">
                {activeMfa.instruction || 'Please provide the requested authentication info.'}
            </p>

            {activeMfa.prompts.map((prompt, index) => (
                <label key={index} className="mfa-field">
                    <span className="mfa-label">{prompt.text}</span>
                    <input
                        type={prompt.echo ? 'text' : 'password'}
                        value={responses[index] ?? ''}
                        onChange={(e) => handleChange(index, e.target.value)}
                        onKeyDown={(e) => { if (e.key === 'Enter') { e.preventDefault(); submit(); } }}
                        className="modal-input"
                        autoFocus={index === 0}
                    />
                </label>
            ))}

            {error && <div className="hostkey-error">{error}</div>}
        </Modal>
    );
};

export default MfaModal;
