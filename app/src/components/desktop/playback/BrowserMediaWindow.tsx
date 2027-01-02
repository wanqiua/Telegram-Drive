import { createPortal } from 'react-dom';
import { useEffect, useRef, useState } from 'react';
import type { ReactNode } from 'react';

export function BrowserMediaWindow({ target, children, onClose }: { target: Window; children: ReactNode; onClose: () => void }) {
    const generation = useRef(0);
    const [root, setRoot] = useState<HTMLElement | null>(null);
    useEffect(() => {
        const initialize = () => {
        const doc = target.document;
        doc.title = 'Telegram Drive';
        doc.documentElement.lang = document.documentElement.lang;
        doc.documentElement.dir = document.documentElement.dir;
        document.querySelectorAll('style, link[rel=stylesheet]').forEach(node => doc.head.appendChild(node.cloneNode(true)));
        doc.body.className = document.body.className;
        doc.documentElement.className = document.documentElement.className;
        const host = doc.getElementById('media-root');
        if (host) setRoot(host);
        };
        if (target.location.pathname.endsWith('/media-window.html') && target.document.readyState === 'complete') initialize();
        target.addEventListener('load', initialize);
        return () => target.removeEventListener('load', initialize);
    }, [target]);
    useEffect(() => {
        const current = ++generation.current;
        const timer = window.setInterval(() => { if (target.closed) onClose(); }, 250);
        return () => { window.clearInterval(timer); queueMicrotask(() => { if (generation.current === current) target.close(); }); };
    }, [target, onClose]);
    return root ? createPortal(children, root) : null;
}
