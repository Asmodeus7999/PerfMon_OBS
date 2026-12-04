/**
 * sensors.js — listens for sensor-update / sensor-error events from the Rust
 * backend and renders the values into the skeleton built by modules/skeleton.js.
 *
 * The sensor data structure emitted from Rust (SensorPayload) is intentionally
 * compatible with the old JSON format so the parsing logic is unchanged:
 *   payload.sensors        — array of SensorEntry
 *   payload.system_info    — { cpu_name, ram_gb, gpus: [{device, vram_gb}] }
 *   payload.fps            — { fps, frame_time_ms } | null  (from PresentMon)
 */
import { listen } from '@tauri-apps/api/event';
import { dom, state, SRC } from './state.js';
import {
    buildSkeleton, setStat, setFpsStat, getThemeClass, applyTheme,
    shortCpuName, shortGpuName, setSubtitleIfChanged,
} from './skeleton.js';
import { updateActiveFpsSource } from './ignored-apps.js';

function findBySrcId(data, srcId, gpuIndex = null) {
    return data.find(e => {
        if (e.srcId !== srcId) return false;
        if (gpuIndex !== null && e.gpu !== 0xFFFFFFFF && e.gpu !== gpuIndex) return false;
        return true;
    }) || null;
}

export function initSensors() {
    let lastErrorMessage = null;
    let lastPayload = null;
    let lastGpuListKey = '';

    function syncGpuSelector(gpus) {
        const key = gpus.map(g => `${g.index}:${g.device}`).join('|');
        if (dom.gpuSelect && key !== lastGpuListKey) {
            lastGpuListKey = key;
            dom.gpuSelect.innerHTML = '';
            if (gpus.length === 0) {
                const opt = document.createElement('option');
                opt.value = '0';
                opt.textContent = 'GPU 0 (Auto)';
                dom.gpuSelect.appendChild(opt);
            } else {
                for (const g of gpus) {
                    const opt = document.createElement('option');
                    opt.value = String(g.index);
                    opt.textContent = `${g.index}: ${g.device}`;
                    dom.gpuSelect.appendChild(opt);
                }
            }
        }

        const activeGpu = gpus.some(g => g.index === state.selectedGpuIndex)
            ? state.selectedGpuIndex
            : (gpus[0]?.index ?? 0);
        if (dom.gpuSelect) dom.gpuSelect.value = String(activeGpu);
        return activeGpu;
    }

    function renderPayload(payload) {
        const data = payload.sensors ?? payload;

        if (!state.built) buildSkeleton();

        const sysInfo  = payload.system_info ?? {};
        const gpus     = sysInfo.gpus ?? [];
        const GPU      = syncGpuSelector(gpus);
        const gpuEntry = gpus.find(g => g.index === GPU) ?? gpus[0] ?? {};

        const cpuLabel  = sysInfo.cpu_name ?? 'CPU';
        const gpuLabel  = gpuEntry.device  ?? 'GPU';
        const ramTotal  = sysInfo.ram_gb   != null ? `${sysInfo.ram_gb} GB` : '';
        const vramTotal = gpuEntry.vram_gb != null ? `${gpuEntry.vram_gb} GB VRAM` : '';

        setSubtitleIfChanged(state.els.cpuShort, shortCpuName(cpuLabel));
        setSubtitleIfChanged(state.els.gpuShort, shortGpuName(gpuLabel));
        setSubtitleIfChanged(state.els.cpuSubtitle, cpuLabel);
        setSubtitleIfChanged(state.els.gpuSubtitle, gpuLabel);
        setSubtitleIfChanged(state.els.ramSubtitle, [ramTotal, vramTotal].filter(Boolean).join(' · '));

        applyTheme(state.els.cpuCard, getThemeClass(cpuLabel));
        applyTheme(state.els.gpuCard, getThemeClass(gpuLabel));

        // Sensor values
        setStat('cpu-temp',  findBySrcId(data, SRC.CPU_TEMPERATURE));
        setStat('cpu-load',  findBySrcId(data, SRC.CPU_USAGE));
        setStat('cpu-power', findBySrcId(data, SRC.CPU_POWER));
        setStat('cpu-clock', findBySrcId(data, SRC.CPU_CLOCK));

        setStat('gpu-temp',  findBySrcId(data, SRC.GPU_TEMPERATURE, GPU));
        setStat('gpu-load',  findBySrcId(data, SRC.GPU_USAGE,       GPU));
        setStat('gpu-power', findBySrcId(data, SRC.GPU_ABS_POWER,   GPU));
        setStat('gpu-clock', findBySrcId(data, SRC.CORE_CLOCK,      GPU));

        const ramUsage = findBySrcId(data, SRC.RAM_USAGE);
        setStat('ram-usage',  ramUsage, ramUsage?.units ?? 'MB');
        setStat('vram-usage', findBySrcId(data, SRC.MEMORY_USAGE, GPU));

        // FPS comes only from the PresentMon sidecar (null when no game is detected)
        const fpsVal   = payload.fps?.fps;
        const ftimeVal = payload.fps?.frame_time_ms;

        setFpsStat('fps',   fpsVal,   0);
        setFpsStat('ftime', ftimeVal, state.currentTheme === 'classic' ? 1 : 2);
        updateActiveFpsSource(payload.fps?.app_name);
    }

    if (dom.gpuSelect) {
        dom.gpuSelect.addEventListener('change', () => {
            const idx = parseInt(dom.gpuSelect.value, 10);
            state.selectedGpuIndex = Number.isNaN(idx) || idx < 0 ? 0 : idx;
            localStorage.setItem('gpu-index', String(state.selectedGpuIndex));
            if (lastPayload) renderPayload(lastPayload);
        });
    }

    // ── Initial state: show loading while Rust backend starts polling ─────────
    dom.container.innerHTML = `
        <div class="loading">
            <div class="spinner"></div>
            Waiting for sensor data...
        </div>`;

    listen('sensor-update', (event) => {
        lastErrorMessage = null;
        lastPayload = event.payload;
        renderPayload(lastPayload);
    }).catch(err => console.error('Failed to listen to sensor-update:', err));

    listen('sensor-error', (event) => {
        const msg = String(event.payload ?? 'Unknown sensor error');
        if (lastErrorMessage === msg) return;
        lastErrorMessage = msg;
        state.built = false;
        dom.container.innerHTML = `
            <div class="loading">
                <div class="spinner"></div>
                <span class="error-text"></span>
            </div>`;
        const textEl = dom.container.querySelector('.error-text');
        if (textEl) textEl.textContent = msg;
    }).catch(err => console.error('Failed to listen to sensor-error:', err));
}