// --- Session menu ------------------------------------------------------
// Lists the server's running terminals, with the LAN access switch below them
// (only the server's own machine is offered it). It only polls while open, and
// keeps its own events away from the terminal's window listeners.

import { sid, clipboardOptIn } from './connection.js';
import { showStatus } from './status.js';

export const sessionMenu = document.getElementById('session-menu');

const sessionButton = sessionMenu.querySelector('button');
const sessionPanel = document.getElementById('session-panel');
let sessionTimer = null;
// Bumped on open and close so a late response is ignored.
let sessionPoll = 0;

function formatAge(secs) {
    if (secs < 5) return 'now';
    if (secs < 60) return secs + 's';
    if (secs < 3600) return Math.floor(secs / 60) + 'm';
    if (secs < 86400) return Math.floor(secs / 3600) + 'h';
    return Math.floor(secs / 86400) + 'd';
}

// Rows are kept and updated in place: replacing them on each poll would
// swallow a click whose press and release straddle it, and drop focus.
const sessionRows = new Map();

function sessionRow(session) {
    let row = sessionRows.get(session.id);
    if (!row) {
        row = document.createElement('a');
        row.href = '?s=' + encodeURIComponent(session.id) + (clipboardOptIn ? '' : '&clipboard=0');
        if (session.id === sid) row.className = 'current';
        for (const name of ['title', 'code', 'age']) {
            const span = document.createElement('span');
            span.className = name;
            row.append(span);
        }
        sessionRows.set(session.id, row);
    }
    [session.title, session.id, formatAge(session.idle_secs)].forEach((text, i) => {
        // Titles come from whatever runs in the PTY: text, never HTML.
        if (row.children[i].textContent !== text) row.children[i].textContent = text;
    });
    return row;
}

// The switch stays one element so a poll cannot swallow a click on it.
const lanButton = document.createElement('button');
lanButton.className = 'lan';
let lan = null;

function showLan(state) {
    lan = state;
    lanButton.textContent = 'LAN access: ' + (lan ? 'on' : 'off');
    lanButton.title = lan
        ? 'Anyone on your network can use these terminals. Click to stop that.'
        : 'Only this computer can use these terminals. Click to open them to your network.';
}

async function fetchLan(options) {
    const response = await fetch('/lan', { cache: 'no-store', ...options });
    if (!response.ok) throw new Error(response.status);
    return (await response.json()).lan;
}

lanButton.addEventListener('mousedown', (e) => e.preventDefault());
lanButton.addEventListener('click', async () => {
    lanButton.disabled = true;
    try {
        showLan(await fetchLan({ method: 'POST', body: String(!lan) }));
    } catch (_) {
        showStatus("couldn't change LAN access");
    }
    lanButton.disabled = false;
});

// Add and remove rows without moving the ones already shown, which
// would blur them.
function showRows(rows) {
    for (const child of [...sessionPanel.children]) {
        if (child !== lanButton && !rows.includes(child)) child.remove();
    }
    for (const row of rows) {
        if (!row.isConnected) sessionPanel.insertBefore(row, lanButton.isConnected ? lanButton : null);
    }
}

async function refreshSessions() {
    const poll = sessionPoll;
    let list = null;
    // Refused to other machines, which then get no switch.
    const access = fetchLan().catch(() => null);
    try {
        const response = await fetch('/sessions', { cache: 'no-store' });
        if (!response.ok) throw new Error(response.status);
        list = await response.json();
    } catch (_) {}
    const state = await access;
    if (poll !== sessionPoll) return;
    if (state !== null && !lanButton.disabled) {
        showLan(state);
        if (!lanButton.isConnected) sessionPanel.append(lanButton);
    }
    if (list) {
        // `sessionRows` keeps the order from when the menu opened, so
        // nothing jumps under the pointer; new terminals go last.
        const live = new Set(list.map(sessionRow));
        showRows([...sessionRows.values()].filter((row) => live.has(row)));
    } else {
        const message = document.createElement('p');
        message.textContent = "can't reach server";
        showRows([message]);
    }
    sessionTimer = setTimeout(refreshSessions, 2000);
}

function setSessionMenu(open) {
    sessionPoll++;
    clearTimeout(sessionTimer);
    sessionPanel.hidden = !open;
    sessionButton.setAttribute('aria-expanded', String(open));
    sessionPanel.replaceChildren();
    sessionRows.clear();
    if (open) refreshSessions();
}

if (window.parent !== window) {
    // An embedding page (Grit) has its own terminal tabs.
    sessionMenu.remove();
} else {
    document.body.classList.add('has-menu');
    for (const type of ['mousedown', 'auxclick', 'contextmenu', 'wheel', 'touchstart']) {
        sessionMenu.addEventListener(type, (e) => e.stopPropagation(), { passive: true });
    }
    // Keeps focus, and so typing, on the terminal.
    sessionButton.addEventListener('mousedown', (e) => e.preventDefault());
    sessionButton.addEventListener('click', () => {
        setSessionMenu(sessionPanel.hidden);
        sessionButton.blur();
    });
    window.addEventListener('keydown', (e) => {
        if (sessionPanel.hidden) return;
        e.stopImmediatePropagation();
        if (e.key === 'Escape') {
            e.preventDefault();
            setSessionMenu(false);
        }
    }, true);
    window.addEventListener('paste', (e) => {
        if (sessionPanel.hidden) return;
        e.preventDefault();
        e.stopImmediatePropagation();
    }, true);
    window.addEventListener('mousedown', (e) => {
        if (!sessionPanel.hidden && !sessionMenu.contains(e.target)) setSessionMenu(false);
    }, true);
}

export const menuOpen = () => !sessionPanel.hidden;
