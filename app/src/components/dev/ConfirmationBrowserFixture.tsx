import { useState } from 'react';
import { createRoot } from 'react-dom/client';
import { ConfirmProvider, useConfirm } from '../../context/ConfirmContext';
import {ensureLanguageResource,i18nInitialized} from '../../i18n';
import '../../App.css';

/** Exercises the actual dialog and feedback without accessing a Telegram session. */
function Caller() {
    const { confirm } = useConfirm();
    const [decisions, setDecisions] = useState<(boolean | null)[]>([]);
    // Mirrors a shortcut firing while a dialog already owns the screen: the
    // request is issued from outside the modal, after it has opened.
    const replaceSoon = () => {
        window.setTimeout(() => void confirm({
            title: 'Sign Out',
            message: 'Are you sure you want to sign out? This will disconnect your active session.',
            confirmText: 'Sign Out', variant: 'danger',
        }).then(value => setDecisions(previous => [...previous, value])), 200);
    };
    return <main className="min-h-screen bg-app-canvas p-8 text-app-text">
        <button type="button" className="quiet-control px-4 py-2" onClick={() => void confirm({
            title: 'Sign Out',
            message: 'Are you sure you want to sign out? This will disconnect your active session.',
            confirmText: 'Sign Out', variant: 'danger',
        }).then(value => setDecisions(previous => [...previous, value]))}>Log Out</button>
        <button type="button" className="quiet-control px-4 py-2" onClick={() => { replaceSoon(); void confirm({
            title: 'Sign Out',
            message: 'Are you sure you want to sign out? This will disconnect your active session.',
            confirmText: 'Sign Out', variant: 'danger',
        }).then(value => setDecisions(previous => [...previous, value])); }}>Open and replace</button>
        <output data-testid="decisions">{JSON.stringify(decisions)}</output>
    </main>;
}

if (import.meta.env.DEV) {
    const target = document.getElementById('confirmation-fixture');
    if (target) void i18nInitialized.then(()=>ensureLanguageResource('en')).then(()=>createRoot(target).render(<ConfirmProvider><Caller /></ConfirmProvider>));
}
