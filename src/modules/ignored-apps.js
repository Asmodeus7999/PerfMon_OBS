/**
 * ignored-apps.js — lets the user exclude extra .exe names from PresentMon FPS detection.
 */
import { invoke } from '@tauri-apps/api/core';
import { dom } from './state.js';

let activeFpsApp = '';

function parseApps(raw) {
    return (raw || '')
        .split(',')
        .map(s => s.trim().toLowerCase())
        .filter(Boolean);
}

async function syncIgnoredApps(raw) {
    localStorage.setItem('ignored-apps', raw);
    try {
        await invoke('set_ignored_apps', { apps: parseApps(raw) });
    } catch (err) {
        console.error('Failed to update ignored apps:', err);
    }
}

export function updateActiveFpsSource(appName) {
    activeFpsApp = (appName || '').trim();
    if (dom.fpsSourceName) {
        dom.fpsSourceName.textContent = activeFpsApp
            ? `Active: ${activeFpsApp}`
            : 'No active FPS source';
    }
    if (dom.btnIgnoreActiveFps) {
        dom.btnIgnoreActiveFps.classList.toggle('hidden', !activeFpsApp);
    }
}

export function initIgnoredApps() {
    if (!dom.ignoredAppsInput) return;

    const saved = localStorage.getItem('ignored-apps') || '';
    dom.ignoredAppsInput.value = saved;
    if (saved.trim()) {
        syncIgnoredApps(saved);
    }

    dom.ignoredAppsInput.addEventListener('change', () => {
        syncIgnoredApps(dom.ignoredAppsInput.value);
    });

    dom.ignoredAppsInput.addEventListener('keydown', (e) => {
        if (e.key === 'Enter') {
            e.preventDefault();
            dom.ignoredAppsInput.blur();
        }
    });

    if (dom.btnIgnoreActiveFps) {
        dom.btnIgnoreActiveFps.addEventListener('click', () => {
            if (!activeFpsApp) return;
            const list = parseApps(dom.ignoredAppsInput.value);
            const target = activeFpsApp.toLowerCase();
            if (!list.includes(target)) {
                list.push(target);
            }
            dom.ignoredAppsInput.value = list.join(', ');
            syncIgnoredApps(dom.ignoredAppsInput.value);
            updateActiveFpsSource('');
        });
    }
}
