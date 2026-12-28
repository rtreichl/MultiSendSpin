// Multi-Room Audio Controller - JavaScript App

// State
let players = {};
let devices = [];
let formats = [];
let connection = null;
let currentBuildVersion = null; // Stored build version for comparison
let isUserInteracting = false; // Track if user is dragging a slider
let pendingUpdate = null; // Store pending updates during interaction

// Debounced volume change for real-time slider updates
let volumeDebounceTimers = {}; // Per-player debounce timers
function setVolumeDebounced(name, volume) {
    // Clear existing timer for this player
    if (volumeDebounceTimers[name]) {
        clearTimeout(volumeDebounceTimers[name]);
    }
    // Set new timer - 100ms debounce for responsive feel without flooding API
    volumeDebounceTimers[name] = setTimeout(() => {
        setVolume(name, volume);
        delete volumeDebounceTimers[name];
    }, 100);
}

/**
 * Check if user is actively interacting with player tiles.
 * Only checks for transient interactions that have clear start/end:
 * - Volume slider is being dragged
 * - Dropdown menu is open on a player card
 */
function isUserInteractingWithPlayers() {
    // Slider drag in progress
    if (isUserInteracting) return true;

    // Any dropdown open on a player card
    if (document.querySelector('.player-card .dropdown-menu.show')) return true;

    return false;
}
let isModalOpen = false; // Pause auto-refresh while modal is open
let serverAvailable = true; // Track whether the backend is reachable
let disconnectedSince = null; // Timestamp when server became unavailable
let gracefulShutdown = false; // True when server sent explicit shutdown notice
let startupComplete = false; // Track whether backend startup is finished
let intentionalSignalRRestart = false; // True when we're deliberately restarting SignalR

function formatBuildVersion(apiInfo) {
    const version = apiInfo?.version;
    if (typeof version === 'string' && version.trim()) {
        return version.trim();
    }

    const build = apiInfo?.build;
    if (typeof build === 'string' && build.trim()) {
        const trimmedBuild = build.trim();
        if (trimmedBuild.startsWith('sha-')) {
            return trimmedBuild;
        }
        return `sha-${trimmedBuild.slice(0, 7)}`;
    }

    return t('build.unknown');
}

async function refreshBuildInfo() {
    const buildVersion = document.getElementById('build-version');
    if (!buildVersion) return;

    try {
        const response = await fetch('./api');
        if (!response.ok) throw new Error('Failed to fetch build info');

        const data = await response.json();
        const formattedVersion = formatBuildVersion(data);
        buildVersion.textContent = formattedVersion;
        buildVersion.title = data?.build ? t('build.full', { build: data.build }) : '';

        // Store the full build string for version comparison
        if (currentBuildVersion === null) {
            // First load - store the version
            currentBuildVersion = data?.build || formattedVersion;
            console.log('Initial build version:', currentBuildVersion);
        }
    } catch (error) {
        console.error('Error fetching build info:', error);
        buildVersion.textContent = t('build.unknown');
        buildVersion.title = '';
    }
}

/**
 * Checks if the backend version has changed and reloads the page if needed.
 * Called on SignalR reconnect and periodically as a fallback.
 */
async function checkVersionAndReload() {
    try {
        const response = await fetch('./api');
        if (!response.ok) return; // Silently fail - backend might be starting

        const data = await response.json();
        const serverVersion = data?.build || formatBuildVersion(data);

        // If we have a stored version and it differs from server, reload
        if (currentBuildVersion !== null && currentBuildVersion !== serverVersion) {
            console.log(`Version changed: ${currentBuildVersion} → ${serverVersion}. Reloading page...`);
            showAlert(t('server_state.updated'), 'info', 2000);

            // Wait 2 seconds to show the alert, then reload
            setTimeout(() => {
                window.location.reload(true); // Hard reload (bypass cache)
            }, 2000);
        }
    } catch (error) {
        // Silently fail - backend might be restarting
        console.debug('Version check failed (backend might be restarting):', error);
    }
}

/**
 * Sets the server availability state and updates the UI accordingly.
 * When unavailable: dims player cards, shows reconnecting banner, disables controls.
 * When available again: removes overlay, hides banner, refreshes state.
 * @param {boolean} available - Whether the server is reachable
 */
function setServerAvailable(available) {
    const playersContainer = document.getElementById('players-container');
    if (serverAvailable === available && playersContainer.classList.contains('server-unavailable') === !available) return;
    serverAvailable = available;

    const banner = document.getElementById('reconnect-banner');
    const bannerText = document.getElementById('reconnect-banner-text');
    const elapsedEl = document.getElementById('reconnect-elapsed');
    const focusWasInBanner = document.activeElement === bannerText;

    if (!available) {
        // Server went away — reset startup tracking so restart shows progress
        startupComplete = false;
        disconnectedSince = Date.now();
        playersContainer.classList.add('server-unavailable');
        banner.classList.add('visible');
        if (bannerText) {
            bannerText.textContent = gracefulShutdown
                ? t('server_state.stopping')
                : t('server_state.unavailable');
            if (playersContainer.contains(document.activeElement)) bannerText.focus({ preventScroll: true });
        }
        for (const toggle of playersContainer.querySelectorAll('[data-bs-toggle="dropdown"].show')) {
            bootstrap.Dropdown.getInstance(toggle)?.hide();
        }
        updatePlayerControls(playersContainer);
        updateReconnectElapsed(); // Start elapsed timer
    } else {
        // Server is back
        const downtimeSec = disconnectedSince ? Math.round((Date.now() - disconnectedSince) / 1000) : 0;
        disconnectedSince = null;
        gracefulShutdown = false;
        playersContainer.classList.remove('server-unavailable');
        updatePlayerControls(playersContainer);
        banner.classList.remove('visible');
        if (elapsedEl) elapsedEl.textContent = '';

        // Update connection badge immediately (don't wait for SignalR handshake)
        const statusBadge = document.getElementById('connection-status');
        if (statusBadge) {
            statusBadge.textContent = t('server_state.connected');
            statusBadge.className = 'badge bg-success me-2';
            if (focusWasInBanner) statusBadge.focus({ preventScroll: true });
        }

        console.log(`Server reconnected after ${downtimeSec}s`);

        // Check if backend startup is still in progress before loading data
        checkStartupAndRecover();
    }
}

/**
 * Checks startup status after reconnection. If backend is still initializing,
 * shows the startup overlay. Otherwise does a full data refresh.
 */
async function checkStartupAndRecover() {
    try {
        const response = await fetch('./api/startup');
        if (response.ok) {
            const progress = await response.json();
            if (!progress.complete) {
                // Backend still starting — show startup overlay, let SignalR events handle transition
                console.log('Server is back but still starting — showing startup overlay');
                renderStartupProgress(progress);
                return;
            }
        }
    } catch {
        // Fetch failed — fall through to normal recovery
    }

    // Startup already complete (or couldn't check) — normal recovery
    startupComplete = true;
    setStartupOverlayVisible(false);

    showAlert(t('server_state.reconnected'), 'success', 3000);
    refreshStatus(true);
    refreshDevices();
    showPage(currentPage);
    checkVersionAndReload();
}

/**
 * Updates the elapsed time shown in the reconnect banner.
 * Runs every second while disconnected.
 */
function updateReconnectElapsed() {
    if (!disconnectedSince) return;

    const elapsedEl = document.getElementById('reconnect-elapsed');
    if (elapsedEl) {
        const seconds = Math.round((Date.now() - disconnectedSince) / 1000);
        if (seconds < 60) {
            elapsedEl.textContent = `(${seconds}s)`;
        } else {
            const mins = Math.floor(seconds / 60);
            const secs = seconds % 60;
            elapsedEl.textContent = `(${mins}m ${secs}s)`;
        }
    }

    setTimeout(updateReconnectElapsed, 1000);
}

/**
 * Shows or hides the startup overlay modal.
 * Content remains visible behind the semi-transparent backdrop.
 * @param {boolean} visible - Whether the overlay should be visible
 */
function setStartupOverlayVisible(visible) {
    const overlay = document.getElementById('startup-overlay');
    if (overlay) {
        if (visible) {
            overlay.classList.remove('hidden');
        } else {
            overlay.classList.add('hidden');
        }
    }
}

/**
 * Renders the startup progress overlay.
 * Shows phase list with status icons. Hides overlay when startup completes.
 * @param {object} progress - { complete: bool, phases: [{ id, name, status, detail }] }
 */
function renderStartupProgress(progress) {
    const overlay = document.getElementById('startup-overlay');
    const phasesEl = document.getElementById('startup-phases');
    if (!overlay || !phasesEl) return;

    if (progress.complete) {
        setStartupOverlayVisible(false);
        return;
    }

    setStartupOverlayVisible(true);

    // Build phase list using DOM manipulation
    phasesEl.innerHTML = '';
    for (const phase of progress.phases) {
        const row = document.createElement('div');
        row.className = 'startup-phase';

        const icon = document.createElement('span');
        icon.className = 'phase-icon';

        if (phase.status === 'InProgress') {
            row.classList.add('active');
            icon.innerHTML = '<i class="fas fa-spinner fa-spin"></i>';
        } else if (phase.status === 'Completed') {
            row.classList.add('completed');
            icon.innerHTML = '<i class="fas fa-check-circle"></i>';
        } else if (phase.status === 'Failed') {
            row.classList.add('failed');
            icon.innerHTML = '<i class="fas fa-times-circle"></i>';
        } else {
            // Pending
            icon.innerHTML = '<i class="fas fa-circle" style="font-size: 0.5rem;"></i>';
        }

        const label = document.createElement('span');
        label.textContent = t('startup.' + phase.id);

        row.appendChild(icon);
        row.appendChild(label);

        if (phase.detail) {
            const detail = document.createElement('span');
            detail.className = 'phase-detail';
            detail.textContent = `— ${serverText(phase.detail)}`;
            row.appendChild(detail);
        }

        phasesEl.appendChild(row);
    }
}

/**
 * Get display name for a device ID.
 * Returns alias if available, otherwise name, otherwise the ID itself.
 * @param {string} deviceId - The device ID (sink name)
 * @returns {string} Human-readable device name
 */
function getDeviceDisplayName(deviceId) {
    if (!deviceId) return t('common.default');

    const device = devices.find(d => d.id === deviceId);
    if (device) {
        return device.alias || device.name || deviceId;
    }
    return deviceId;  // Fallback to ID if device not found
}

/** Where a player plays: the zone or sound card, by the name the user gave it. */
function getConnectionInfo(deviceId) {
    if (!deviceId) return t('players.device_default');
    const device = devices.find(d => d.id === deviceId);
    if (!device) return deviceId;
    const name = device.alias || device.name;
    return device.sinkType ? t('players.zone', { name }) : name;
}

// XSS protection
function escapeHtml(text) {
    const div = document.createElement('div');
    div.textContent = text;
    return div.innerHTML;
}

// Escape string for JavaScript single-quoted string literals in onclick handlers
function escapeJsString(str) {
    return str.replace(/\\/g, '\\\\').replace(/'/g, "\\'");
}

// Escape for a double-quoted HTML attribute value (encodes & < > and ").
function escapeAttr(value) {
    return escapeHtml(String(value)).replace(/"/g, '&quot;');
}

// Escape a value to sit inside a single-quoted JS string literal that is itself
// inside a double-quoted HTML attribute (e.g. onclick="fn('...')").
function escapeJsAttr(value) {
    return escapeAttr(escapeJsString(String(value)));
}

// Extract simplified USB port identifier from full device path
// e.g., "...AppleUSB20HubPort@02341200..." -> "Port 4.1.2"
function extractUsbPort(usbPath) {
    if (!usbPath) return null;

    // Look for USB hub port patterns in the path
    // macOS: AppleUSB20HubPort@XXXXXXXX
    const portMatches = usbPath.match(/HubPort@([0-9a-fA-F]+)/g);
    if (portMatches && portMatches.length > 0) {
        // Extract port numbers from hex addresses
        // Format is typically: 0234XYZZ where X=hub port, Y=sub-port, ZZ=00
        // e.g., 02340000=port 0, 02341000=port 1.0, 02341100=port 1.1, 02341200=port 1.2
        const ports = portMatches.map(m => {
            const hex = m.match(/@([0-9a-fA-F]+)/)[1];
            // Extract digits at positions 4 and 5
            const major = parseInt(hex.charAt(4), 16);
            const minor = parseInt(hex.charAt(5), 16);
            return minor > 0 ? `${major}.${minor}` : `${major}`;
        });
        return t('common.port', { number: ports.join('-') });
    }

    // Linux path pattern: look for usb port numbers like "1-2.3"
    const linuxMatch = usbPath.match(/(\d+-[\d.]+)/);
    if (linuxMatch) {
        return t('common.port', { number: linuxMatch[1] });
    }

    return null;
}

// Format sample rate for display (e.g., 48000 -> "48kHz", 192000 -> "192kHz")
function formatSampleRate(rate) {
    if (rate >= 1000) {
        return (rate / 1000) + 'kHz';
    }
    return rate + 'Hz';
}

// Format date/time for compact display (e.g., "2/1/26 11:05")
function formatShortDateTime(dateStr) {
    if (!dateStr) return '—';
    return new Date(dateStr).toLocaleString(language, { dateStyle: 'short', timeStyle: 'short' });
}

/**
 * Format a channel name for display (e.g., "front-left" → "Front L")
 * @param {string} channel - The channel name from PulseAudio
 * @returns {string} Human-readable channel name
 */
function formatChannelName(channel) {
    const map = {
        'front-left': t('channels.short.front_left'), 'front-right': t('channels.short.front_right'),
        'rear-left': t('channels.short.rear_left'), 'rear-right': t('channels.short.rear_right'),
        'front-center': t('channels.short.front_center'), 'lfe': t('channels.lfe'),
        'side-left': t('channels.short.side_left'), 'side-right': t('channels.short.side_right'),
        'mono': t('channels.short.mono')
    };
    return map[channel?.toLowerCase()] || channel || t('common.unknown');
}

/**
 * Determines the connection type of an audio device from its identifiers and ID.
 * Uses device.bus_path (sysfs path) and device ID for detection:
 * - HDMI: device ID contains "hdmi" (HDMI audio output)
 * - USB: bus_path contains "/usb"
 * - PCI: bus_path contains "/pci" but NOT "/usb" (USB devices are on PCI USB controllers)
 * - Bluetooth: device ID starts with "bluez_" (no sysfs bus_path)
 * @param {object} device - Device object with id and identifiers properties
 * @returns {string} 'hdmi', 'usb', 'pci', 'bluetooth', or 'unknown'
 */
function getDeviceBusType(device) {
    if (!device) return 'unknown';

    const deviceId = device.id || '';

    // Check for HDMI first (HDMI devices are on PCI but should show HDMI icon)
    if (deviceId.toLowerCase().includes('hdmi')) return 'hdmi';

    // Check for Bluetooth (bluez devices don't have sysfs bus_path)
    if (deviceId.startsWith('bluez_')) return 'bluetooth';

    // Check bus_path from identifiers (most reliable for USB vs PCI)
    const busPath = device.identifiers?.busPath;
    if (busPath) {
        if (busPath.includes('/usb')) return 'usb';
        if (busPath.includes('/pci')) return 'pci';
    }

    // Fallback: Check device ID patterns for USB/PCI
    if (deviceId.includes('.usb-')) return 'usb';
    if (deviceId.includes('.pci-')) return 'pci';

    return 'unknown';
}

/**
 * Determines the connection type of a sound card from its name and active profile.
 * Card names follow PulseAudio naming conventions:
 * - HDMI: active profile contains "hdmi" (HDMI-only cards like GPU audio)
 * - USB: "alsa_card.usb-..."
 * - PCI: "alsa_card.pci-..."
 * - Bluetooth: "bluez_card.XX_XX_XX..."
 * @param {string} cardName - The card name from PulseAudio
 * @param {string} [activeProfile] - Optional active profile name for HDMI detection
 * @returns {string} 'hdmi', 'usb', 'pci', 'bluetooth', or 'unknown'
 */
function getCardBusType(cardName, activeProfile) {
    if (!cardName) return 'unknown';
    if (cardName.startsWith('bluez_')) return 'bluetooth';
    if (cardName.includes('.usb-')) return 'usb';
    if (cardName.includes('.pci-')) {
        // Check if this is an HDMI-only card (like GPU audio)
        // by checking if the active profile is HDMI
        if (activeProfile && activeProfile.toLowerCase().includes('hdmi')) {
            return 'hdmi';
        }
        return 'pci';
    }
    return 'unknown';
}

/**
 * Gets the appropriate Font Awesome icon class for a connection type.
 * @param {string} busType - The connection type ('hdmi', 'usb', 'pci', 'bluetooth', or 'unknown')
 * @returns {string} Font Awesome icon class
 */
function getBusTypeIcon(busType) {
    switch (busType) {
        case 'bluetooth': return 'fab fa-bluetooth-b';
        case 'usb': return 'fab fa-usb';
        case 'hdmi': return 'fas fa-tv';  // TV/monitor icon for HDMI
        case 'pci': return 'fas fa-microchip';
        default: return 'fas fa-volume-up';
    }
}

/**
 * Gets a human-readable label for a connection type.
 * @param {string} busType - The connection type ('hdmi', 'usb', 'pci', 'bluetooth', or 'unknown')
 * @returns {string} Human-readable connection type label
 */
function getBusTypeLabel(busType) {
    switch (busType) {
        case 'bluetooth': return 'Bluetooth';
        case 'usb': return 'USB';
        case 'hdmi': return 'HDMI';
        case 'pci': return t('cards.bus_internal');
        default: return t('cards.bus_other');
    }
}

// Initialize app
document.addEventListener('DOMContentLoaded', async () => {
    await textsReady;
    // Set up SignalR connection immediately (available before startup completes)
    setupSignalR();

    // Stop all polling when tab is hidden to reduce VM scheduling pressure
    document.addEventListener('visibilitychange', () => {
        if (document.hidden) {
            // Stop stats polling
            if (statsInterval) {
                clearTimeout(statsInterval);
                statsInterval = null;
            }
            // Stop home page polling
            if (pollTimer) {
                clearTimeout(pollTimer);
                pollTimer = null;
            }
        } else {
            // Resume appropriate polling when tab becomes visible
            const statsModal = document.getElementById('statsForNerdsModal');
            if (statsModal && statsModal.classList.contains('show') && currentStatsPlayer) {
                // Stats modal is open - resume stats polling
                fetchAndRenderStats().then(() => {
                    if (currentStatsPlayer) {
                        statsInterval = setTimeout(function pollStats() {
                            fetchAndRenderStats().then(() => {
                                if (currentStatsPlayer) {
                                    statsInterval = setTimeout(pollStats, 2000);
                                }
                            });
                        }, 2000);
                    }
                });
            } else {
                // No modal open - resume home page polling
                schedulePoll();
            }
        }
    });

    // Check startup progress first — show overlay if backend is still initializing
    try {
        const startupResponse = await fetch('./api/startup');
        if (startupResponse.ok) {
            const progress = await startupResponse.json();
            renderStartupProgress(progress);

            if (progress.complete) {
                startupComplete = true;
            }
        } else {
            // Endpoint not available (shouldn't happen) — assume complete
            startupComplete = true;
            setStartupOverlayVisible(false);
        }
    } catch {
        // Server not reachable yet — show overlay, hide main content
        startupComplete = false;
        setStartupOverlayVisible(true);
    }

    // Load data that doesn't depend on startup completion
    await refreshBuildInfo();

    // Only load player/device data if startup is already complete
    if (startupComplete) await showStartedProgram();

    // Set up volume slider preview
    const volumeSlider = document.getElementById('initialVolume');
    const volumeValue = document.getElementById('initialVolumeValue');
    if (volumeSlider && volumeValue) {
        volumeSlider.addEventListener('input', () => {
            volumeValue.textContent = volumeSlider.value + '%';
        });
    }

    // Adaptive polling: fast (500ms) when server is unavailable, normal (5s) otherwise
    let pollTimer = null;
    function schedulePoll() {
        const delay = serverAvailable ? 5000 : 500;
        pollTimer = setTimeout(async () => {
            await refreshStatus();
            schedulePoll();
        }, delay);
    }
    schedulePoll();

    // Periodic version check (every 30 seconds) as fallback
    setInterval(checkVersionAndReload, 30000);

    // Apply pending updates when dropdown closes (Bootstrap event)
    document.addEventListener('hidden.bs.dropdown', (event) => {
        // Only care about dropdowns inside player cards
        if (event.target.closest('.player-card') && pendingUpdate) {
            console.log('Dropdown closed - applying pending update');
            players = pendingUpdate.players;
            pendingUpdate = null;
            renderPlayers();
        }
    });

});

// SignalR setup
function setupSignalR() {
    const statusBadge = document.getElementById('connection-status');

    // SignalR is optional - use polling as fallback
    if (typeof signalR === 'undefined') {
        console.log('SignalR not available, using polling');
        statusBadge.textContent = t('server_state.polling');
        statusBadge.className = 'badge bg-info me-2';
        return;
    }

    connection = new signalR.HubConnectionBuilder()
        .withUrl('./hubs/status')
        .withAutomaticReconnect({
            nextRetryDelayInMilliseconds: (retryContext) => {
                // Exponential backoff: 1s, 2s, 4s, 8s, 16s, capped at 30s
                // Retries forever (never returns null)
                return Math.min(1000 * Math.pow(2, retryContext.previousRetryCount), 30000);
            }
        })
        .build();

    connection.on('ServerShuttingDown', () => {
        console.log('Server sent graceful shutdown notification');
        gracefulShutdown = true;
        setServerAvailable(false);
    });

    connection.on('StartupProgress', (progress) => {
        console.log('Startup progress:', progress);
        renderStartupProgress(progress);

        if (progress.complete && !startupComplete) {
            startupComplete = true;
            console.log('Startup complete — loading initial data');
            showStartedProgram();
        }
    });

    connection.on('PlayerStatusUpdate', (data) => {
        console.log('Status update:', data);
        if (data.players) {
            // Convert array to object keyed by name (same as refreshStatus)
            players = {};
            (data.players || []).forEach(p => {
                players[p.name] = p;
            });

            // If user is interacting with player tiles, defer the update
            if (isUserInteractingWithPlayers()) {
                console.log('Deferring update - user is interacting with players');
                pendingUpdate = { players: { ...players } };
            } else {
                renderPlayers();
            }
        }
    });

    connection.on('DeviceListChanged', async () => {
        console.log('Device list changed, refreshing devices...');
        await refreshDevices();
    });

    connection.on('TriggerBoardReconnected', (data) => {
        console.log('Relay board reconnected:', data);
        showAlert(serverText(data.message) || t('relays.board_reconnected'), 'success', 5000);

        if (currentPage === 'relays') {
            loadTriggers();
        }
    });

    connection.onreconnecting(() => {
        statusBadge.textContent = t('server_state.reconnecting');
        statusBadge.className = 'badge bg-warning me-2';
        setServerAvailable(false);

        // Connection dropped — if graceful shutdown, transition message after a short delay
        // so user sees "shutting down..." before it changes to "shut down..."
        if (gracefulShutdown) {
            setTimeout(() => {
                if (gracefulShutdown && !serverAvailable) {
                    const bannerText = document.getElementById('reconnect-banner-text');
                    if (bannerText) bannerText.textContent = t('server_state.stopped');
                }
            }, 3000);
        }
    });

    connection.onreconnected(() => {
        statusBadge.textContent = t('server_state.connected');
        statusBadge.className = 'badge bg-success me-2';
        setServerAvailable(true);
    });

    connection.onclose(() => {
        statusBadge.textContent = t('server_state.disconnected');
        statusBadge.className = 'badge bg-danger me-2';

        // Don't reset server availability if we're intentionally restarting SignalR
        if (!intentionalSignalRRestart) {
            setServerAvailable(false);
        }

        if (gracefulShutdown) {
            setTimeout(() => {
                if (gracefulShutdown && !serverAvailable) {
                    const bannerText = document.getElementById('reconnect-banner-text');
                    if (bannerText) bannerText.textContent = t('server_state.stopped');
                }
            }, 3000);
        }
    });

    connection.start()
        .then(async () => {
            statusBadge.textContent = t('server_state.connected');
            statusBadge.className = 'badge bg-success me-2';

            // Re-fetch startup status in case we missed SignalR broadcasts during connection
            // (startup phases may have completed before SignalR was connected)
            if (!startupComplete) {
                try {
                    const response = await fetch('./api/startup');
                    if (response.ok) {
                        const progress = await response.json();
                        renderStartupProgress(progress);
                        if (progress.complete) {
                            startupComplete = true;
                            showStartedProgram();
                        }
                    }
                } catch { /* ignore - will retry via polling */ }
            }
        })
        .catch(err => {
            console.log('SignalR connection failed, using polling:', err);
            statusBadge.textContent = t('server_state.polling');
            statusBadge.className = 'badge bg-info me-2';
        });
}

// API calls
async function refreshStatus(force = false, manual = false) {
    // Skip auto-refresh while modal is open (unless forced)
    if (isModalOpen && !force) {
        return;
    }

    // Show spinner on manual refresh (user clicked button)
    const refreshBtn = document.querySelector('[onclick="refreshStatus(true, true)"]');
    let originalContent = null;
    if (manual && refreshBtn) {
        originalContent = refreshBtn.innerHTML;
        refreshBtn.innerHTML = '<i class="fas fa-spinner fa-spin me-1"></i>' + th('players.refreshing') + '';
        refreshBtn.disabled = true;
    }

    try {
        // If manual refresh, also refresh devices and cards
        if (manual) {
            const [devicesRes, cardsRes, playersRes] = await Promise.all([
                fetch('./api/devices/refresh', { method: 'POST' }),
                fetch('./api/cards'),
                fetch('./api/players')
            ]);

            if (!playersRes.ok) throw new Error(t('players.load_failed'));

            const devicesData = devicesRes.ok ? await devicesRes.json() : null;
            const cardsData = cardsRes.ok ? await cardsRes.json() : null;
            const playersData = await playersRes.json();

            // Update players
            players = {};
            (playersData.players || []).forEach(p => {
                players[p.name] = p;
            });

            // Defer DOM update if user is interacting with player tiles
            if (isUserInteractingWithPlayers()) {
                pendingUpdate = { players: { ...players } };
            } else {
                renderPlayers();
            }

            // Show toast - warn if device refresh failed
            const playerCount = Object.keys(players).length;
            if (!devicesRes.ok) {
                showAlert(t('players.refreshed_partly', { count: playerCount }), 'warning', 4000);
            } else {
                const deviceCount = devicesData?.count ?? '?';
                const cardCount = cardsData?.cards?.length ?? '?';
                showAlert(t('players.refreshed', { players: playerCount, devices: deviceCount, cards: cardCount }), 'success', 3000);
            }
        } else {
            // Auto-refresh or force-refresh: just fetch players (existing behavior)
            const response = await fetch('./api/players');
            if (!response.ok) throw new Error(t('players.load_failed'));

            const data = await response.json();
            players = {};
            (data.players || []).forEach(p => {
                players[p.name] = p;
            });

            // Defer DOM update if user is interacting with player tiles
            if (isUserInteractingWithPlayers()) {
                pendingUpdate = { players: { ...players } };
            } else {
                renderPlayers();
            }
        }

        // Server responded successfully — if it was previously unavailable, recover
        if (!serverAvailable) {
            setServerAvailable(true);

            // Restart SignalR if not connected (server restart invalidates old connection)
            if (connection && connection.state !== signalR.HubConnectionState.Connected) {
                console.log(`Server is back — restarting SignalR (was ${connection.state})`);
                const statusBadge = document.getElementById('connection-status');
                // Set flag so onclose doesn't reset serverAvailable
                intentionalSignalRRestart = true;
                // Stop the stale connection (cancels any in-flight reconnect attempts)
                connection.stop()
                    .catch(() => {})
                    .then(() => connection.start())
                    .then(() => {
                        intentionalSignalRRestart = false;
                        statusBadge.textContent = t('server_state.connected');
                        statusBadge.className = 'badge bg-success me-2';
                    })
                    .catch(err => {
                        intentionalSignalRRestart = false;
                        console.log('SignalR restart failed, will retry on next poll:', err);
                        // Allow next poll to retry SignalR restart
                        if (connection.state !== signalR.HubConnectionState.Connected) {
                            serverAvailable = false;
                        }
                    });
            }
        }
    } catch (error) {
        console.error('Error refreshing status:', error);

        if (manual) {
            showAlert(t('players.refresh_failed', { error: error.message }), 'danger', 5000);
        }

        // During startup, errors are expected — don't trigger server-unavailable state
        if (!startupComplete) return;

        // Mark server as unavailable (only on polling failures, not forced refresh)
        if (!force) {
            setServerAvailable(false);
        }
    } finally {
        // Restore button state
        if (manual && refreshBtn && originalContent) {
            refreshBtn.innerHTML = originalContent;
            refreshBtn.disabled = false;
        }
    }
}

// Map a persisted format preference onto one of this device's option ids, mirroring how the
// server resolves it. Legacy values ("all", and two-part "codec-rate" with no bit depth) are
// still valid on the wire but never appear verbatim in the options list.
function resolveFormatId(saved, options, defaultFormatId) {
    if (!saved || saved === 'all') return defaultFormatId;
    if (options.some(o => o.id === saved)) return saved;

    // "flac-48000" -> the best depth this device offers at that codec/rate (options are best-first)
    const withDepth = options.find(o => o.id.startsWith(`${saved}-`));
    return withDepth ? withDepth.id : saved;
}

// Populate the advertised-format dropdown from what the selected device can actually do.
// `desiredValue` keeps a player's saved format selected even when it predates this list.
// Returns the option id that ended up selected, or null if the fetch failed.
async function refreshFormats(deviceId = null, desiredValue = null) {
    const formatSelect = document.getElementById('advertisedFormat');
    if (!formatSelect) return null;

    // null means "keep what's selected"; '' means "reset to the device's default"
    const keepValue = desiredValue !== null ? desiredValue : formatSelect.value;

    try {
        const query = deviceId ? `?device=${encodeURIComponent(deviceId)}` : '';
        const response = await fetch(`./api/players/formats${query}`);
        if (!response.ok) throw new Error('Failed to fetch formats');

        const data = await response.json();
        formats = data.formats || [];
        const defaultFormatId = data.defaultFormatId || null;

        formatSelect.replaceChildren();
        formats.forEach(format => {
            const option = document.createElement('option');
            option.value = format.id;
            option.textContent = format.id === defaultFormatId ? t('players.format_default', { name: format.label }) : format.label;
            option.title = format.description;
            formatSelect.appendChild(option);
        });

        const resolved = resolveFormatId(keepValue, formats, defaultFormatId);

        // A saved format this device genuinely cannot do must stay visible, not silently change
        if (resolved && !formats.some(f => f.id === resolved)) {
            const option = document.createElement('option');
            option.value = resolved;
            option.textContent = t('players.format_unsupported', { name: resolved });
            formatSelect.insertBefore(option, formatSelect.firstChild);
        }

        formatSelect.value = resolved || defaultFormatId || '';
        return formatSelect.value;
    } catch (error) {
        console.error('Error refreshing formats:', error);
        return null;
    }
}

async function refreshDevices(currentDeviceId = null) {
    currentDeviceId ??= document.getElementById('playerForm').dataset.originalDevice;
    try {
        // Fetch devices, cards, and sinks in parallel
        const [devicesResponse, cardsResponse, sinksResponse] = await Promise.all([
            fetch('./api/devices'),
            fetch('./api/cards'),
            fetch('./api/sinks')
        ]);

        if (!devicesResponse.ok) throw new Error('Failed to fetch devices');

        const devicesData = await devicesResponse.json();
        devices = devicesData.devices || [];

        // Build card description map if cards request succeeded
        let cardDescriptions = new Map(); // cardIndex -> description
        if (cardsResponse.ok) {
            const cardsData = await cardsResponse.json();
            const cards = cardsData.cards || [];
            // Update global soundCards for use by getConnectionInfo()
            soundCards = cards;
            // Build map of card index to description
            cards.forEach(c => {
                cardDescriptions.set(c.index, c.description || c.name);
            });
        }

        // Get remap master sinks to auto-hide from player creation
        let remapMasterSinks = new Set();
        if (sinksResponse.ok) {
            const sinksData = await sinksResponse.json();
            const sinks = sinksData.sinks || [];
            // Collect all masterSink values from loaded remap sinks
            sinks.forEach(sink => {
                if (sink.type === 'Remap' && sink.state === 'Loaded' && sink.masterSink) {
                    remapMasterSinks.add(sink.masterSink);
                }
            });
        }

        // Filter devices for player creation:
        // - Exclude devices with hidden = true (manually hidden via wizard)
        // - Exclude devices that are remap masters (auto-hidden)
        // - But always include currentDeviceId if provided (for edit mode)
        const visibleDevices = devices.filter(device => {
            // Always include current device when editing
            if (currentDeviceId && device.id === currentDeviceId) return true;
            // Filter out manually hidden devices
            if (device.hidden) return false;
            // Filter out remap master sinks
            if (remapMasterSinks.has(device.id)) return false;
            return true;
        });

        // Identically-described cards are only tellable apart by their card number
        const hardwareLabel = makeCardDisambiguator(
            visibleDevices.filter(d => !d.sinkType),
            d => d.name,
            d => d.cardIndex
        );

        // Update device selects
        const selects = document.querySelectorAll('#audioDevice, #editAudioDevice');
        selects.forEach(select => {
            const currentValue = select.value;
            select.innerHTML = '<option value="" disabled selected>' + th('common.select_device') + '</option>';
            visibleDevices.forEach(device => {
                const option = document.createElement('option');
                option.value = device.id;
                // Format display name based on device type with Sink:/Device: prefix
                let displayName;
                if (device.sinkType) {
                    // Custom sink: show "Sink: name (description)" if description exists
                    displayName = device.alias ? t('players.zone_alias', { name: device.name, alias: device.alias }) : t('players.zone', { name: device.name });
                } else {
                    // Hardware device: device.name is already correct from PulseAudio, but
                    // duplicate cards share it, so add the card number when it repeats.
                    const cardName = hardwareLabel(device);
                    displayName = device.alias ? t('players.device_alias', { name: cardName, alias: device.alias }) : cardName;
                }
                if (device.isDefault) displayName += t('players.suffix_default');
                // Mark hidden/remap devices when shown for edit
                if (currentDeviceId && device.id === currentDeviceId) {
                    if (device.hidden) displayName += t('players.suffix_hidden');
                    else if (remapMasterSinks.has(device.id)) displayName += t('players.suffix_master');
                }
                option.textContent = displayName;
                select.appendChild(option);
            });
            if (currentDeviceId && !visibleDevices.some(device => device.id === currentDeviceId)) {
                select.add(new Option(t('players.device_gone', { name: currentDeviceId }), currentDeviceId), 1);
            }
            if ([...select.options].some(option => option.value === currentValue)) {
                select.value = currentValue;
            }
        });
    } catch (error) {
        console.error('Error refreshing devices:', error);
    }
}

// Open the modal in Add mode
async function openAddPlayerModal(opener = document.getElementById('addPlayerButton')) {
    isModalOpen = true;

    // Reset form
    document.getElementById('playerForm').reset();
    delete document.getElementById('playerForm').dataset.originalDevice;
    document.getElementById('editingPlayerName').value = '';
    document.getElementById('initialVolumeValue').textContent = '75%';
    document.getElementById('autoResume').checked = false; // Default to off for new players

    // Set modal to Add mode
    document.getElementById('playerModalIcon').className = 'fas fa-plus-circle me-2';
    document.getElementById('playerModalTitleText').textContent = t('players.add_title');
    document.getElementById('playerModalSubmitIcon').className = 'fas fa-plus me-1';
    document.getElementById('playerModalSubmitText').textContent = t('players.add');

    // Refresh devices and formats
    await refreshDevices();
    await refreshFormats(document.getElementById('audioDevice').value, '');

    const modalElement = document.getElementById('playerModal');
    const modal = new bootstrap.Modal(modalElement);
    modalElement.addEventListener('hidden.bs.modal', () => {
        isModalOpen = false;
        if (opener?.isConnected) opener.focus({ preventScroll: true });
    }, { once: true });
    modal.show(opener);
}

// Open the modal in Edit mode with player data
async function openEditPlayerModal(playerName, focusFormat = false) {
    isModalOpen = true;

    try {
        // Fetch current player data
        const response = await fetch(`./api/players/${encodeURIComponent(playerName)}`);
        if (!response.ok) {
            throw new Error(t('players.load_one_failed'));
        }
        const player = await response.json();

        // Reset form first
        const form = document.getElementById('playerForm');
        form.reset();
        form.dataset.originalDevice = player.device ?? '';

        // Store original name for update logic
        document.getElementById('editingPlayerName').value = playerName;

        // Populate form with current values
        document.getElementById('playerName').value = player.name;
        document.getElementById('serverUrl').value = player.serverUrl || '';
        document.getElementById('initialVolume').value = player.startupVolume;
        document.getElementById('initialVolumeValue').textContent = player.startupVolume + '%';
        document.getElementById('autoResume').checked = player.autoResume || false;

        // Set device dropdown (pass current device to include it even if hidden/remap master)
        await refreshDevices(player.device);
        const audioDeviceSelect = document.getElementById('audioDevice');
        if (player.device) {
            audioDeviceSelect.value = player.device;
        }

        // Populate the advertised format dropdown from this player's device.
        // An unset format means "device default" - show it as such rather than guessing an id.
        // Track the id that was actually selected, so re-saving an untouched legacy value
        // ("flac-48000", "all") does not read as a change and needlessly restart the player.
        const savedFormat = player.advertisedFormat || '';
        const selectedFormat = await refreshFormats(player.device, savedFormat);
        form.dataset.originalFormat = selectedFormat ?? savedFormat;

        // Set modal to Edit mode
        document.getElementById('playerModalIcon').className = 'fas fa-edit me-2';
        document.getElementById('playerModalTitleText').textContent = t('players.edit_title');
        document.getElementById('playerModalSubmitIcon').className = 'fas fa-save me-1';
        document.getElementById('playerModalSubmitText').textContent = t('common.save_changes');

        if (focusFormat) {
            document.getElementById('playerModal').addEventListener('shown.bs.modal', () => {
                document.getElementById('advertisedFormat').focus();
            }, { once: true });
        }
        const modal = new bootstrap.Modal(document.getElementById('playerModal'));
        modal.show();

        // Reset flag when modal closes
        document.getElementById('playerModal').addEventListener('hidden.bs.modal', () => {
            isModalOpen = false;
            delete form.dataset.originalDevice;
        }, { once: true });
    } catch (error) {
        isModalOpen = false;
        console.error('Error opening edit modal:', error);
        showAlert(error.message, 'danger');
    }
}

// Save player (handles both add and edit)
async function savePlayer() {
    const form = document.getElementById('playerForm');
    const editingName = document.getElementById('editingPlayerName').value;
    const isEditing = editingName !== '';

    const name = document.getElementById('playerName').value.trim();
    const device = document.getElementById('audioDevice').value;
    const serverUrl = document.getElementById('serverUrl').value.trim();
    const volume = parseInt(document.getElementById('initialVolume').value);

    if (!name) {
        showAlert(t('players.enter_name'), 'warning');
        return;
    }

    if (!device && (!isEditing || form.dataset.originalDevice !== '')) {
        showAlert(t('players.select_device'), 'warning');
        return;
    }

    // Disable submit button to prevent double-click
    const submitBtn = document.getElementById('playerModalSubmit');
    submitBtn.disabled = true;

    try {
        if (isEditing) {
            // Edit mode: Use PUT to update config, then restart if needed
            const updatePayload = {
                name: name !== editingName ? name : undefined,  // Only include if changed
                device: device !== form.dataset.originalDevice ? device : undefined,
                serverUrl: serverUrl || ''  // Empty string = mDNS discovery
                // Note: volume is NOT included here - we update startup volume separately
                // so it doesn't affect current playback
            };

            // Only send the format when the user actually changed it - it forces a restart
            const originalFormat = form.dataset.originalFormat || '';
            const currentFormat = document.getElementById('advertisedFormat').value || '';
            if (currentFormat !== originalFormat) {
                updatePayload.advertisedFormat = currentFormat;
            }

            const response = await fetch(`./api/players/${encodeURIComponent(editingName)}`, {
                method: 'PUT',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify(updatePayload)
            });

            if (!response.ok) {
                const error = await response.json();
                throw new Error(serverText(error.message) || t('players.update_failed'));
            }

            const result = await response.json();
            const finalName = result.playerName || name;
            const wasRenamed = name !== editingName;

            // Update startup volume separately (doesn't affect current playback)
            const startupVolumeResponse = await fetch(`./api/players/${encodeURIComponent(finalName)}/startup-volume`, {
                method: 'PUT',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ volume })
            });
            if (!startupVolumeResponse.ok) {
                console.warn('Failed to update startup volume');
            }

            // Update auto-resume setting
            const autoResume = document.getElementById('autoResume').checked;
            const autoResumeResponse = await fetch(`./api/players/${encodeURIComponent(finalName)}/auto-resume`, {
                method: 'PUT',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ enabled: autoResume })
            });
            if (!autoResumeResponse.ok) {
                console.warn('Failed to update auto-resume setting');
            }

            // Close modal and reset form
            bootstrap.Modal.getInstance(document.getElementById('playerModal')).hide();
            document.getElementById('playerForm').reset();
            document.getElementById('initialVolumeValue').textContent = '75%';

            // Show appropriate message based on changes
            if (result.needsRestart) {
                // Restart to announce the new name without changing the Sendspin identity.
                const restartResponse = await fetch(`./api/players/${encodeURIComponent(finalName)}/restart`, {
                    method: 'POST'
                });
                if (!restartResponse.ok) {
                    console.warn('Restart request failed, player may need manual restart');
                }
                // Refresh status AFTER restart completes
                await refreshStatus(true);
                if (wasRenamed) {
                    showAlert(t('players.renamed', { name: finalName }), 'success');
                } else {
                    showAlert(t('players.updated_restarted', { name: finalName }), 'success');
                }
            } else {
                await refreshStatus(true);
                showAlert(t('players.updated', { name: finalName }), 'success');
            }
        } else {
            // Add mode: Create new player
            const payload = {
                name,
                device,  // Device is required
                serverUrl: serverUrl || null,
                volume,
                persist: true
            };

            const advertisedFormat = document.getElementById('advertisedFormat').value;
            if (advertisedFormat) {
                payload.advertisedFormat = advertisedFormat;
            }

            const response = await fetch('./api/players', {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify(payload)
            });

            if (!response.ok) {
                const error = await response.json();
                throw new Error(serverText(error.message) || t('players.create_failed'));
            }

            // Update auto-resume setting for the new player
            const autoResume = document.getElementById('autoResume').checked;
            if (autoResume) {
                // Only call API if enabled (default is false)
                const autoResumeResponse = await fetch(`./api/players/${encodeURIComponent(name)}/auto-resume`, {
                    method: 'PUT',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({ enabled: autoResume })
                });
                if (!autoResumeResponse.ok) {
                    console.warn('Failed to update auto-resume setting');
                }
            }

            // Close modal and refresh
            bootstrap.Modal.getInstance(document.getElementById('playerModal')).hide();
            document.getElementById('playerForm').reset();
            document.getElementById('initialVolumeValue').textContent = '75%';
            await refreshStatus(true);

            showAlert(t('players.created', { name }), 'success');
        }
    } catch (error) {
        console.error('Error saving player:', error);
        showAlert(error.message, 'danger');
    } finally {
        submitBtn.disabled = false;
    }
}

async function deletePlayer(name) {
    if (!await showConfirm(t('players.delete_title'), t('players.delete_confirm', { name }), t('common.delete'), 'btn-danger')) {
        return;
    }

    try {
        const response = await fetch(`./api/players/${encodeURIComponent(name)}`, {
            method: 'DELETE'
        });

        if (!response.ok) {
            const error = await response.json();
            throw new Error(serverText(error.message) || t('players.delete_failed'));
        }

        await refreshStatus();
        showAlert(t('players.deleted', { name }), 'success');
    } catch (error) {
        console.error('Error deleting player:', error);
        showAlert(error.message, 'danger');
    }
}

async function stopPlayer(name) {
    if (!await showConfirm(t('players.stop_title'), t('players.stop_confirm', { name }), t('players.stop'), 'btn-warning')) {
        return;
    }

    try {
        const response = await fetch(`./api/players/${encodeURIComponent(name)}/stop`, {
            method: 'POST'
        });

        if (!response.ok) {
            const error = await response.json();
            throw new Error(serverText(error.message) || t('players.stop_failed'));
        }

        await refreshStatus();
        showAlert(t('players.stopped', { name }), 'info');
    } catch (error) {
        console.error('Error stopping player:', error);
        showAlert(error.message, 'danger');
    }
}

async function restartPlayer(name) {
    try {
        const response = await fetch(`./api/players/${encodeURIComponent(name)}/restart`, {
            method: 'POST'
        });

        if (!response.ok) {
            const error = await response.json();
            throw new Error(serverText(error.message) || t('players.restart_failed'));
        }

        await refreshStatus();
        showAlert(t('players.restarted', { name }), 'success');
    } catch (error) {
        console.error('Error restarting player:', error);
        showAlert(error.message, 'danger');
    }
}

async function setVolume(name, volume) {
    try {
        const response = await fetch(`./api/players/${encodeURIComponent(name)}/volume`, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ volume: parseInt(volume) })
        });

        if (!response.ok) {
            const error = await response.json();
            throw new Error(serverText(error.message) || t('players.volume_failed'));
        }

        // Update local state
        if (players[name]) {
            players[name].volume = volume;
        }
        // Also update in pendingUpdate so other player updates aren't lost
        if (pendingUpdate?.players?.[name]) {
            pendingUpdate.players[name] = players[name];
        }
    } catch (error) {
        console.error('Error setting volume:', error);
        showAlert(error.message, 'danger');
    }
}

/**
 * Get the display state for a player's mute button.
 * Returns icon, class, and label based on mute state.
 */
function getPlayerMuteDisplayState(player) {
    const isMuted = player?.isMuted || false;
    return {
        isMuted,
        label: isMuted ? t('common.unmute') : t('common.mute'),
        labelFor: name => t(isMuted ? 'common.unmute_name' : 'common.mute_name', { name }),
        icon: isMuted ? 'fa-volume-mute' : 'fa-volume-up',
        iconClass: isMuted ? 'text-danger' : 'text-success'
    };
}

/**
 * Toggle the mute state for a player.
 */
function togglePlayerMute(playerName) {
    const player = players[playerName];
    const isMuted = player?.isMuted || false;
    return setPlayerMute(playerName, !isMuted);
}

/**
 * Set the mute state for a player.
 * This is software mute on the audio pipeline (not hardware sink).
 * Syncs bidirectionally with Music Assistant.
 */
async function setPlayerMute(playerName, muted) {
    // Find and disable the button during the API call
    const card = document.querySelector(`.player-card[data-player="${CSS.escape(playerName)}"]`);
    const button = card?.querySelector('.card-mute-toggle');
    if (button) button.disabled = true;

    try {
        const response = await fetch(`./api/players/${encodeURIComponent(playerName)}/mute`, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ muted })
        });

        if (!response.ok) {
            const error = await response.json();
            throw new Error(serverText(error.message) || t('players.mute_failed'));
        }

        // Update local state
        if (players[playerName]) {
            players[playerName].isMuted = muted;
        }
        // Also update in pendingUpdate so other player updates aren't lost
        if (pendingUpdate?.players?.[playerName]) {
            pendingUpdate.players[playerName] = players[playerName];
        }

        // Update button UI
        if (button) {
            const state = getPlayerMuteDisplayState({ isMuted: muted });
            const icon = button.querySelector('i');
            if (icon) {
                icon.className = `fas ${state.icon} ${state.iconClass}`;
            }
            button.setAttribute('aria-label', state.labelFor(playerName));
            button.setAttribute('title', state.label);
        }
    } catch (error) {
        console.error('Error setting mute state:', error);
        showAlert(error.message, 'danger');
    } finally {
        if (button) button.disabled = false;
    }
}


async function setDelay(name, delayMs) {
    // Clamp value to valid range
    delayMs = Math.max(0, Math.min(5000, parseInt(delayMs) || 0));

    // Update input field to show clamped value
    const input = document.getElementById('delayInput');
    if (input) input.value = delayMs;

    try {
        const response = await fetch(`./api/players/${encodeURIComponent(name)}/offset`, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ delayMs: delayMs })
        });

        if (!response.ok) {
            const error = await response.json();
            throw new Error(serverText(error.message) || t('players.delay_failed'));
        }

        // Update local state
        if (players[name]) {
            players[name].delayMs = delayMs;
        }

        // Show "Saved" indicator briefly
        const indicator = document.getElementById('delaySavedIndicator');
        if (indicator) {
            indicator.style.opacity = '1';
            setTimeout(() => { indicator.style.opacity = '0'; }, 1500);
        }
    } catch (error) {
        console.error('Error setting delay:', error);
        showAlert(error.message, 'danger');
    }
}

function adjustDelay(name, delta) {
    const input = document.getElementById('delayInput');
    if (!input) return;

    const currentValue = parseInt(input.value) || 0;
    const newValue = Math.max(0, Math.min(5000, currentValue + delta));
    input.value = newValue;
    setDelay(name, newValue);
}

async function showPlayerStats(name) {
    const player = players[name];
    if (!player) return;

    // Output delay applies in place (the server re-anchors timing on change), so no
    // player restart is needed when the stats modal closes.

    const modal = document.getElementById('playerStatsModal');
    const body = document.getElementById('playerStatsBody');

    // Determine Device vs Sink label based on sinkType
    const device = devices.find(d => d.id === player.device);
    const isCustomSink = device?.sinkType != null;
    const deviceLabel = isCustomSink ? t('details.zone') : t('details.device');

    // Format device/sink display value - show ID with alias/description if available
    let deviceDisplayValue;
    if (!player.device) {
        deviceDisplayValue = t('common.default');
    } else if (device) {
        if (isCustomSink) {
            // Custom sink: show "sinkName (description)" or just "sinkName"
            deviceDisplayValue = device.alias ? `${device.name} (${device.alias})` : device.name;
        } else {
            // Hardware device: show "description (alias)" or just "description"
            deviceDisplayValue = device.alias ? `${device.name} (${device.alias})` : device.name;
        }
    } else {
        deviceDisplayValue = player.device;  // Fallback to raw ID
    }

    // Server display - three fields
    const serverName = player.serverName || '—';
    const serverAddress = player.connectedAddress || '—';
    const discoveryMethod = player.serverUrl ? t('details.server_manual') : t('details.server_auto');

    // Output format - use device already looked up above
    const outputFormat = device
        ? `${formatSampleRate(device.defaultSampleRate)} ${device.bitDepth || 32}-bit float`
        : t('common.unknown');

    // Check if player is playing to show receiving format
    const isPlaying = player.state === 'Playing' || player.state === 'Buffering';
    let artworkUrl;
    if (player.currentTrack?.artworkUrl) {
        try {
            const url = new URL(player.currentTrack.artworkUrl, document.baseURI);
            if (url.protocol === 'https:' || url.protocol === 'http:') artworkUrl = url.href;
        } catch { /* Invalid artwork URLs have no preview. */ }
    }
    const playerId = escapeJsAttr(name);

    body.innerHTML = `
        <div class="row">
            <div class="col-md-6">
                <h6 class="text-muted text-uppercase small">${th('details.configuration')}</h6>
                <table class="table table-sm">
                    <tr><td><strong>${th('details.name')}</strong></td><td>${escapeHtml(player.name)}</td></tr>
                    <tr><td><strong>${escapeHtml(deviceLabel)}</strong></td><td>${escapeHtml(deviceDisplayValue)}</td></tr>
                    <tr><td><strong>${th('details.server')}</strong></td><td>${escapeHtml(serverName)}</td></tr>
                    <tr><td><strong>${th('details.address')}</strong></td><td>${escapeHtml(serverAddress)}</td></tr>
                    <tr><td><strong>${th('details.discovery')}</strong></td><td>${escapeHtml(discoveryMethod)}</td></tr>
                    <tr><td><strong>${th('details.preferred_format')}</strong></td><td>${escapeHtml(player.preferredFormatLabel || t('details.unavailable'))}</td></tr>
                    ${isPlaying ? `<tr><td><strong>${th('details.receiving')}</strong></td><td id="receivingFormat"><span class="text-muted">${th('common.loading')}</span></td></tr>` : ''}
                    <tr><td><strong>${th('details.output')}</strong></td><td>${escapeHtml(outputFormat)}</td></tr>
                </table>
            </div>
            <div class="col-md-6">
                <h6 class="text-muted text-uppercase small">${th('details.status')}</h6>
                <table class="table table-sm">
                    <tr><td><strong>${th('details.state')}</strong></td><td><span class="badge bg-${getStateBadgeClass(player.state)}">${escapeHtml(getStateDisplayName(player))}</span></td></tr>
                    <tr><td><strong>${th('details.clock_synced')}</strong></td><td>${player.isClockSynced ? '<i class="fas fa-check text-success"></i> ' + th('common.yes') : th('details.clock_not_synced')}</td></tr>
                    <tr><td><strong>${th('details.muted')}</strong></td><td>${player.isMuted ? th('common.yes') : th('common.no')}</td></tr>
                    <tr><td><strong>${th('details.latency')}</strong></td><td>${player.outputLatencyMs}ms</td></tr>
                    <tr><td><strong>${th('details.created')}</strong></td><td>${formatShortDateTime(player.createdAt)}</td></tr>
                    ${player.connectedAt ? `<tr><td><strong>${th('details.connected')}</strong></td><td>${formatShortDateTime(player.connectedAt)}</td></tr>` : ''}
                    ${player.errorMessage ? `<tr><td><strong>${th('details.error')}</strong></td><td class="text-danger">${escapeHtml(serverText(player.errorMessage))}</td></tr>` : ''}
                </table>
            </div>
        </div>
        ${player.currentTrack?.title ? `
        <div class="now-playing-section mt-3 p-3 bg-body-tertiary rounded">
            <h6 class="text-muted text-uppercase small mb-2"><i class="fas fa-music me-1"></i>${th('details.now_playing')}</h6>
            <div class="d-flex align-items-center">
                ${artworkUrl ? `<img src="${escapeAttr(artworkUrl)}" class="rounded me-3" style="width: 60px; height: 60px; object-fit: cover;" alt="${th('details.album_art')}">` : ''}
                <div>
                    <div class="fw-semibold track-title" title="${escapeAttr(player.currentTrack.title)}">${escapeHtml(player.currentTrack.title)}</div>
                    ${player.currentTrack.artist ? `<div class="text-muted small track-artist" title="${escapeAttr(player.currentTrack.artist)}">${escapeHtml(player.currentTrack.artist)}</div>` : ''}
                    ${player.currentTrack.album ? `<div class="text-muted small track-album" title="${escapeAttr(player.currentTrack.album)}">${escapeHtml(player.currentTrack.album)}</div>` : ''}
                </div>
            </div>
        </div>
        ` : ''}
        <h6 class="text-muted text-uppercase small mt-3">${th('details.output_delay')}</h6>
        <p class="text-muted small mb-2">
            <i class="fas fa-info-circle me-1"></i>
            ${th('details.output_delay_text')}
        </p>
        <div class="delay-control d-flex align-items-center gap-2 flex-wrap">
            <button class="btn btn-outline-secondary btn-sm" onclick="adjustDelay('${playerId}', -10)" title="${th('details.delay_less')}">
                <i class="fas fa-minus"></i>
            </button>
            <div class="input-group input-group-sm delay-input-group">
                <input type="number" class="form-control text-center" id="delayInput" aria-label="${th('details.output_delay_label')}"
                    value="${player.delayMs}" min="0" max="5000" step="10"
                    onchange="setDelay('${playerId}', this.value)"
                    onkeydown="if(event.key==='Enter'){setDelay('${playerId}', this.value); event.preventDefault();}">
                <span class="input-group-text">ms</span>
            </div>
            <button class="btn btn-outline-secondary btn-sm" onclick="adjustDelay('${playerId}', 10)" title="${th('details.delay_more')}">
                <i class="fas fa-plus"></i>
            </button>
            <small class="text-muted">${th('details.output_delay_range')}</small>
            <span id="delaySavedIndicator" class="text-success small" style="opacity: 0; transition: opacity 0.3s;"><i class="fas fa-check"></i> ${th('details.saved')}</span>
        </div>
    `;

    bootstrap.Modal.getOrCreateInstance(modal).show();

    // Fetch receiving format if player is playing (one-time fetch, not in audio hot path)
    if (isPlaying) {
        try {
            const response = await fetch(`./api/players/${encodeURIComponent(name)}/stats`);
            if (response.ok) {
                const stats = await response.json();
                const receivingEl = document.getElementById('receivingFormat');
                if (receivingEl && stats.audioFormat) {
                    const fmt = stats.audioFormat;
                    receivingEl.textContent = [player.receivingFormatLabel || fmt.inputFormat, fmt.inputBitrate].filter(Boolean).join(' ');
                } else if (receivingEl) {
                    receivingEl.textContent = '—';
                }
            }
        } catch (e) {
            const receivingEl = document.getElementById('receivingFormat');
            if (receivingEl) receivingEl.textContent = '—';
        }
    }
}

function updatePlayerControls(container) {
    const disabled = container.classList.contains('server-unavailable');
    for (const control of container.querySelectorAll('.player-card [data-player-control]')) {
        control.disabled = disabled;
    }
}

// Render players
function renderPlayers() {
    const container = document.getElementById('players-container');
    const playerNames = Object.keys(players);
    const focused = document.activeElement;
    const focusedPlayer = focused?.closest('.player-card')?.dataset.player;
    const focusedControl = focused?.dataset.playerControl;

    if (playerNames.length === 0) {
        container.innerHTML = `
            <div class="empty-state">
                <i class="fas fa-volume-mute"></i>
                <h2>${th('players.none_title')}</h2>
                <p>${th('players.none_text')}</p>
            </div>
        `;
        if (focusedPlayer) document.getElementById('addPlayerButton')?.focus();
        return;
    }

    container.innerHTML = playerNames.map(name => {
        const player = players[name];
        const id = escapeJsAttr(name);
        const mute = getPlayerMuteDisplayState(player);
        const place = getConnectionInfo(player.device);
        const trouble = STATES_WITH_TROUBLE.includes(player.state) || player.errorMessage;
        const note = player.state === 'WaitingForDevice' ? t('players.device_missing_hint') : serverText(player.errorMessage);
        const action = (call, text, danger = false) => `<li><button type="button" class="dropdown-item${danger ? ' text-danger' : ''}" data-player-control="${text}" onclick="${call}">${th(text)}</button></li>`;

        return `
            <article class="panel player-card ${player.state === 'Playing' ? 'is-playing' : trouble ? 'has-trouble' : ''}" data-player="${escapeAttr(name)}">
                <div class="panel-head">
                    <h2 title="${escapeAttr(player.name)}">${escapeHtml(player.name)}</h2>
                    <div class="dropdown">
                        <button type="button" class="icon-button" data-player-control="menu" data-bs-toggle="dropdown" aria-expanded="false" aria-label="${th('common.more_actions', { name })}">
                            <i class="fas fa-ellipsis-vertical" aria-hidden="true"></i>
                        </button>
                        <ul class="dropdown-menu dropdown-menu-end">
                            ${action(`openEditPlayerModal('${id}')`, 'common.edit')}
                            ${action(`showPlayerStats('${id}')`, 'players.details')}
                            ${action(`openStatsForNerds('${id}')`, 'players.technical')}
                            ${action(`restartPlayer('${id}')`, 'players.restart')}
                            ${action(`stopPlayer('${id}')`, 'players.stop')}
                            <li><hr class="dropdown-divider"></li>
                            ${action(`deletePlayer('${id}')`, 'common.delete', true)}
                        </ul>
                    </div>
                </div>
                <div class="player-state"><i class="fas ${STATE_ICONS[player.state] ?? 'fa-circle'}" aria-hidden="true"></i>${escapeHtml(getStateDisplayName(player))}</div>
                <div class="player-place">
                    <span title="${escapeAttr(place)}">${escapeHtml(place)}</span>
                    <button type="button" class="btn btn-link" data-player-control="format" onclick="openEditPlayerModal('${id}', true)" title="${th('players.format_change')}">${escapeHtml(player.receivingFormatLabel || player.preferredFormatLabel || t('players.format_change'))}</button>
                </div>
                ${note ? `<div class="panel-note" title="${escapeAttr(note)}">${escapeHtml(note)}</div>` : ''}
                <div class="player-volume" title="${th('players.volume_hint')}">
                    <button type="button" class="icon-button card-mute-toggle" data-player-control="mute" title="${escapeAttr(mute.label)}" aria-label="${escapeAttr(mute.labelFor(name))}" onclick="togglePlayerMute('${id}')">
                        <i class="fas ${mute.icon} ${mute.iconClass}" aria-hidden="true"></i>
                    </button>
                    <input type="range" class="form-range volume-slider" data-player-control="volume" min="0" max="100" value="${player.volume}" aria-label="${th('common.volume_of', { name })}"
                        onchange="setVolume('${id}', this.value)"
                        oninput="this.nextElementSibling.textContent = this.value + '%'; setVolumeDebounced('${id}', this.value)">
                    <span class="volume-display">${player.volume}%</span>
                </div>
            </article>
        `;
    }).join('');

    updatePlayerControls(container);
    // Attach interaction tracking to all volume sliders
    attachSliderInteractionHandlers();

    if (focusedPlayer && focusedControl) {
        const card = [...container.children].find(card => card.dataset.player === focusedPlayer);
        const control = card && [...card.querySelectorAll('[data-player-control]')]
            .find(control => control.dataset.playerControl === focusedControl);
        if (control?.matches('.volume-slider') && Object.hasOwn(volumeDebounceTimers, focusedPlayer)) {
            control.value = focused.value;
            control.nextElementSibling.textContent = `${focused.value}%`;
        }
        control?.focus({ preventScroll: true });
        if (!control || document.activeElement !== control) {
            const fallback = card?.querySelector('[data-player-control="menu"]') ?? document.getElementById('addPlayerButton');
            fallback?.focus({ preventScroll: true });
        }
    }
}

/**
 * Attaches mousedown/mouseup/touchstart/touchend handlers to volume sliders
 * to track user interaction and prevent DOM updates during drag.
 */
function attachSliderInteractionHandlers() {
    const sliders = document.querySelectorAll('.volume-slider');

    sliders.forEach(slider => {
        // Mouse events
        slider.addEventListener('mousedown', () => {
            isUserInteracting = true;
            console.log('Slider interaction started (mouse)');
        });

        // Touch events
        slider.addEventListener('touchstart', () => {
            isUserInteracting = true;
            console.log('Slider interaction started (touch)');
        });
    });

    // Global handlers for mouse/touch release
    // These fire when user releases anywhere, not just on the slider
    const handleInteractionEnd = () => {
        if (isUserInteracting) {
            isUserInteracting = false;
            console.log('Slider interaction ended');

            // Apply any pending updates
            if (pendingUpdate) {
                console.log('Applying pending update');
                players = pendingUpdate.players;
                pendingUpdate = null;
                renderPlayers();
            }
        }
    };

    // Use 'once: false' and remove old listeners to avoid duplicates
    document.removeEventListener('mouseup', handleInteractionEnd);
    document.removeEventListener('touchend', handleInteractionEnd);
    document.addEventListener('mouseup', handleInteractionEnd);
    document.addEventListener('touchend', handleInteractionEnd);
}

/**
 * Disposes all existing Bootstrap tooltips to prevent memory leaks and conflicts.
 * Also removes any orphaned tooltip popover elements from the DOM.
 */
function disposeTooltips() {
    const tooltipElements = document.querySelectorAll('[data-bs-toggle="tooltip"]');
    tooltipElements.forEach(element => {
        const tooltip = bootstrap.Tooltip.getInstance(element);
        if (tooltip) {
            tooltip.dispose();
        }
    });

    // Aggressively remove any orphaned tooltip popovers from the DOM
    // These can be left behind when tooltips are disposed while visible
    const orphanedTooltips = document.querySelectorAll('.tooltip');
    orphanedTooltips.forEach(tooltipElement => {
        tooltipElement.remove();
    });
}


const STATE_ICONS = {
    Playing: 'fa-play', Connected: 'fa-check', Starting: 'fa-hourglass-half', Stopped: 'fa-stop',
    Reconnecting: 'fa-rotate', WaitingForServer: 'fa-magnifying-glass', WaitingForDevice: 'fa-plug'
};
const STATES_WITH_TROUBLE = ['Reconnecting', 'WaitingForDevice'];

function getStateBadgeClass(state) {
    const stateMap = {
        'Playing': 'success',
        'Connected': 'success',
        'Buffering': 'warning',
        'Starting': 'info',
        'Connecting': 'info',
        'Created': 'secondary',
        'Stopped': 'secondary',
        'Error': 'danger',
        'Reconnecting': 'warning',
        'WaitingForServer': 'info'
    };
    return stateMap[state] || 'secondary';
}

function getStateDisplayName(player) {
    if (player.state === 'WaitingForServer') return t('players.searching');
    if (player.state === 'Reconnecting' && player.reconnectionAttempts) {
        return t('players.reconnecting', { attempt: player.reconnectionAttempts });
    }
    return t('players.state.' + player.state);
}

// Alert helpers
/**
 * Show a toast notification
 * @param {string} message - The message to display
 * @param {string} type - 'success', 'danger', 'warning', or 'info'
 * @param {number} duration - Auto-hide delay in milliseconds (0 = no auto-hide)
 */
function showAlert(message, type = 'info', duration = 5000) {
    message = serverText(message);
    const container = document.getElementById('toast-container');

    // Create toast element
    const toastEl = document.createElement('div');
    toastEl.className = 'toast';
    toastEl.setAttribute('role', 'alert');
    toastEl.setAttribute('aria-live', 'polite');
    toastEl.setAttribute('aria-atomic', 'true');

    // Icon mapping
    const typeConfig = {
        success: { icon: 'fa-check-circle', color: 'text-success', title: t('alert.success') },
        danger: { icon: 'fa-exclamation-circle', color: 'text-danger', title: t('alert.error') },
        warning: { icon: 'fa-exclamation-triangle', color: 'text-warning', title: t('alert.warning') },
        info: { icon: 'fa-info-circle', color: 'text-info', title: t('alert.info') }
    };

    const config = typeConfig[type] || typeConfig.info;

    toastEl.innerHTML = `
        <div class="toast-header">
            <i class="fas ${config.icon} ${config.color} me-2"></i>
            <strong class="me-auto">${escapeHtml(config.title)}</strong>
            <button type="button" class="btn-close" data-bs-dismiss="toast" aria-label="${th('common.close')}"></button>
        </div>
        <div class="toast-body">
            ${escapeHtml(message)}
        </div>
    `;

    container.appendChild(toastEl);

    // Initialize Bootstrap toast
    const toast = new bootstrap.Toast(toastEl, {
        autohide: duration > 0,
        delay: duration
    });

    toast.show();

    // Remove from DOM after hidden
    toastEl.addEventListener('hidden.bs.toast', () => {
        toastEl.remove();
    });
}

// ========== Stats for Nerds ==========
let statsInterval = null;
let currentStatsPlayer = null;
let isStatsFetching = false;
let cachedHardwareInfo = null; // Cache hardware format info (static during playback)
let statsPanelInitialized = false; // Track if panel structure has been created

function openStatsForNerds(playerName) {
    // Clear any existing interval first to prevent multiple polling loops
    if (statsInterval) {
        clearInterval(statsInterval);
        statsInterval = null;
    }

    currentStatsPlayer = playerName;
    cachedHardwareInfo = null; // Clear cache - will be populated on first fetch
    statsPanelInitialized = false; // Will rebuild panel structure on first render

    // Update player name in modal header
    const playerNameSpan = document.getElementById('statsPlayerName');
    if (playerNameSpan) {
        playerNameSpan.textContent = '• ' + playerName;
    }

    // Show modal
    const modal = new bootstrap.Modal(document.getElementById('statsForNerdsModal'));
    modal.show();

    // Start non-overlapping polling: waits for each request to complete
    // before scheduling the next, preventing request pileup under load.
    async function pollStats() {
        if (!currentStatsPlayer) return;
        await fetchAndRenderStats();
        if (currentStatsPlayer) {
            statsInterval = setTimeout(pollStats, 2000);
        }
    }
    pollStats();

    // Stop polling when modal closes
    document.getElementById('statsForNerdsModal').addEventListener('hidden.bs.modal', () => {
        clearTimeout(statsInterval);
        statsInterval = null;
        currentStatsPlayer = null;
    }, { once: true });
}

async function fetchAndRenderStats() {
    if (!currentStatsPlayer) return;
    if (isStatsFetching) return; // Prevent overlapping requests

    isStatsFetching = true;
    try {
        const response = await fetch(`./api/players/${encodeURIComponent(currentStatsPlayer)}/stats`);
        if (!response.ok) {
            throw new Error('Failed to fetch stats');
        }
        const stats = await response.json();

        // Cache hardware info on first fetch (static during playback)
        if (!cachedHardwareInfo && stats.audioFormat) {
            cachedHardwareInfo = {
                hardwareFormat: stats.audioFormat.hardwareFormat,
                hardwareSampleRate: stats.audioFormat.hardwareSampleRate,
                hardwareBitDepth: stats.audioFormat.hardwareBitDepth
            };
        }

        // Use cached hardware info for rendering
        if (cachedHardwareInfo && stats.audioFormat) {
            stats.audioFormat.hardwareFormat = cachedHardwareInfo.hardwareFormat;
            stats.audioFormat.hardwareSampleRate = cachedHardwareInfo.hardwareSampleRate;
            stats.audioFormat.hardwareBitDepth = cachedHardwareInfo.hardwareBitDepth;
        }

        renderStatsPanel(stats);
    } catch (error) {
        console.error('Error fetching stats:', error);
        const body = document.getElementById('statsForNerdsBody');
        body.innerHTML = `
            <div class="text-center py-4">
                <i class="fas fa-exclamation-triangle text-warning mb-2" style="font-size: 2rem;"></i>
                <p class="text-muted mb-0">${th('stats.failed')}</p>
            </div>
        `;
    } finally {
        isStatsFetching = false;
    }
}

function renderStatsPanel(stats) {
    const body = document.getElementById('statsForNerdsBody');

    // First render: create the full structure with IDs
    // Note: innerHTML used here with static template strings (no user input) - safe
    if (!statsPanelInitialized) {
        body.innerHTML = `
            <!-- Hero Section: At-a-glance health indicator -->
            <div class="stats-hero" id="stats-hero">
                <div class="stats-hero-status">
                    <div class="stats-hero-indicator" id="stats-hero-indicator"></div>
                    <div class="stats-hero-text">
                        <span class="stats-hero-label" id="stats-hero-label">${th('stats.checking')}</span>
                        <span class="stats-hero-detail" id="stats-hero-detail"></span>
                    </div>
                </div>
                <div class="stats-hero-metrics">
                    <div class="stats-hero-metric">
                        <span class="stats-hero-metric-value" id="stats-hero-sync"></span>
                        <span class="stats-hero-metric-label">${th('stats.sync')}</span>
                    </div>
                    <div class="stats-hero-metric">
                        <span class="stats-hero-metric-value" id="stats-hero-buffer"></span>
                        <span class="stats-hero-metric-label">${th('stats.buffer')}</span>
                    </div>
                    <div class="stats-hero-metric">
                        <span class="stats-hero-metric-value" id="stats-hero-timing"></span>
                        <span class="stats-hero-metric-label">${th('stats.timing')}</span>
                    </div>
                </div>
            </div>

            <!-- Identity Section (debug info moved from Player Details) -->
            <div class="stats-section">
                <div class="stats-section-header">${th('stats.identity')}</div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.client_id')}</span>
                    <span id="stats-client-id" class="stats-value"><code></code></span>
                </div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.sdk_version')}</span>
                    <span id="stats-sdk-version" class="stats-value info"></span>
                </div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.server_time')}</span>
                    <span id="stats-server-time" class="stats-value"></span>
                </div>
            </div>

            <!-- Audio Format Section -->
            <div class="stats-section">
                <div class="stats-section-header">${th('stats.audio_format')}</div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.input')}</span>
                    <span id="stats-input-format" class="stats-value info"></span>
                </div>
                <div class="stats-row" id="stats-bitrate-row" style="display: none;">
                    <span class="stats-label">${th('stats.bitrate')}</span>
                    <span id="stats-input-bitrate" class="stats-value"></span>
                </div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.output')}</span>
                    <span id="stats-output-format" class="stats-value info"></span>
                </div>
                <div class="stats-row" id="stats-hardware-row" style="display: none;">
                    <span class="stats-label">${th('stats.hardware')}</span>
                    <span id="stats-hardware-format" class="stats-value info"></span>
                </div>
            </div>

            <!-- Sync Status Section -->
            <div class="stats-section">
                <div class="stats-section-header">${th('stats.sync_status')}</div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.sync_error')}</span>
                    <span id="stats-sync-error" class="stats-value"></span>
                </div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.status')}</span>
                    <span id="stats-sync-status" class="stats-value"></span>
                </div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.playback_active')}</span>
                    <span id="stats-playback-active" class="stats-value"></span>
                </div>
            </div>

            <!-- Buffer Section -->
            <div class="stats-section">
                <div class="stats-section-header">${th('stats.buffer')}</div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.buffered')}</span>
                    <span id="stats-buffered" class="stats-value"></span>
                </div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.underruns')}</span>
                    <span id="stats-underruns" class="stats-value"></span>
                </div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.overruns')}</span>
                    <span id="stats-overruns" class="stats-value"></span>
                </div>
            </div>

            <!-- Sync Correction Section -->
            <div class="stats-section">
                <div class="stats-section-header">${th('stats.sync_correction')}</div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.mode')}</span>
                    <span id="stats-correction-mode" class="stats-value"></span>
                </div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.threshold')}</span>
                    <span id="stats-threshold" class="stats-value"></span>
                </div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.frames_dropped')}</span>
                    <span id="stats-frames-dropped" class="stats-value"></span>
                </div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.frames_inserted')}</span>
                    <span id="stats-frames-inserted" class="stats-value"></span>
                </div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.dropped_overflow')}</span>
                    <span id="stats-dropped-overflow" class="stats-value"></span>
                </div>
            </div>

            <!-- Clock Sync Section -->
            <div class="stats-section">
                <div class="stats-section-header">${th('stats.clock_sync')}</div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.status')}</span>
                    <span class="stats-value">
                        <span class="sync-indicator">
                            <span id="stats-clock-dot" class="sync-dot"></span>
                            <span id="stats-clock-status"></span>
                        </span>
                    </span>
                </div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.clock_offset')}</span>
                    <span id="stats-clock-offset" class="stats-value"></span>
                </div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.uncertainty')}</span>
                    <span id="stats-uncertainty" class="stats-value"></span>
                </div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.drift_rate')}</span>
                    <span id="stats-drift-rate" class="stats-value"></span>
                </div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.measurements')}</span>
                    <span id="stats-measurements" class="stats-value"></span>
                </div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.output_latency')}</span>
                    <span id="stats-output-latency" class="stats-value"></span>
                </div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.static_delay')}</span>
                    <span id="stats-static-delay" class="stats-value"></span>
                </div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.timing_source')}</span>
                    <span id="stats-timing-source" class="stats-value"></span>
                </div>
            </div>

            <!-- Throughput Section -->
            <div class="stats-section">
                <div class="stats-section-header">${th('stats.throughput')}</div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.samples_written')}</span>
                    <span id="stats-samples-written" class="stats-value"></span>
                </div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.samples_read')}</span>
                    <span id="stats-samples-read" class="stats-value"></span>
                </div>
            </div>

            <!-- Buffer Diagnostics Section -->
            <div class="stats-section">
                <div class="stats-section-header">
                    <i class="fas fa-stethoscope me-1"></i>${th('stats.buffer_diagnostics')}
                </div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.state')}</span>
                    <span id="stats-diag-state" class="stats-value"></span>
                </div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.fill_level')}</span>
                    <span id="stats-fill-level" class="stats-value"></span>
                </div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.pipeline_state')}</span>
                    <span id="stats-pipeline-state" class="stats-value info"></span>
                </div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.has_received')}</span>
                    <span id="stats-has-received" class="stats-value"></span>
                </div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.dropped_overflow')}</span>
                    <span id="stats-diag-dropped" class="stats-value"></span>
                </div>
                <div class="stats-row">
                    <span class="stats-label">${th('stats.smoothed_error')}</span>
                    <span id="stats-smoothed-sync" class="stats-value"></span>
                </div>
            </div>
        `;
        statsPanelInitialized = true;
    }

    // Update values only (no DOM structure changes)

    // Hero Section: At-a-glance health indicator
    updateHeroSection(stats);

    // Client ID from player object (not from stats API)
    const player = players[currentStatsPlayer];
    if (player) {
        const clientIdEl = document.getElementById('stats-client-id');
        if (clientIdEl) {
            clientIdEl.innerHTML = `<code>${escapeHtml(player.clientId)}</code>`;
        }
    }

    // SDK version and server time for debugging
    updateStatsValue('stats-sdk-version', stats.sdkVersion || t('build.unknown'));
    updateStatsValue('stats-server-time', stats.serverTime || '--');

    updateStatsValue('stats-input-format', stats.audioFormat.inputFormat);

    // Bitrate row - show/hide and update
    const bitrateRow = document.getElementById('stats-bitrate-row');
    if (stats.audioFormat.inputBitrate) {
        bitrateRow.style.display = '';
        updateStatsValue('stats-input-bitrate', stats.audioFormat.inputBitrate);
    } else {
        bitrateRow.style.display = 'none';
    }

    updateStatsValue('stats-output-format', stats.audioFormat.outputFormat);

    // Hardware row - show/hide and update
    const hardwareRow = document.getElementById('stats-hardware-row');
    if (stats.audioFormat.hardwareFormat) {
        hardwareRow.style.display = '';
        updateStatsValue('stats-hardware-format',
            `${stats.audioFormat.hardwareFormat} ${stats.audioFormat.hardwareSampleRate}Hz ${stats.audioFormat.hardwareBitDepth}-bit`);
    } else {
        hardwareRow.style.display = 'none';
    }

    // Sync Status - use smoothed error (what actually drives corrections)
    const smoothedSyncErrorMs = stats.diagnostics.smoothedSyncErrorUs / 1000;
    updateStatsValueWithClass('stats-sync-error', formatMs(smoothedSyncErrorMs), getSyncErrorClass(smoothedSyncErrorMs));
    updateStatsValueWithClass('stats-sync-status',
        stats.sync.isWithinTolerance ? t('stats.within_tolerance') : t('stats.correcting'),
        stats.sync.isWithinTolerance ? 'good' : 'warning');
    updateStatsValueWithClass('stats-playback-active',
        stats.sync.isPlaybackActive ? t('common.yes') : t('common.no'),
        stats.sync.isPlaybackActive ? 'good' : 'muted');

    // Buffer
    updateStatsValue('stats-buffered', `${stats.buffer.bufferedMs}ms / ${stats.buffer.targetMs}ms`);
    updateStatsValueWithClass('stats-underruns', formatCount(stats.buffer.underruns),
        stats.buffer.underruns > 0 ? 'bad' : 'good');
    updateStatsValueWithClass('stats-overruns', formatCount(stats.buffer.overruns),
        stats.buffer.overruns > 0 ? 'warning' : 'good');

    // Sync Correction
    updateStatsValueWithClass('stats-correction-mode', t('stats.correction.' + stats.correction.mode), getCorrectionModeClass(stats.correction.mode));
    updateStatsValue('stats-threshold', `${stats.correction.thresholdMs}ms`);
    updateStatsValueWithClass('stats-frames-dropped', formatSampleCount(stats.correction.framesDropped),
        stats.correction.framesDropped > 0 ? 'warning' : '');
    updateStatsValueWithClass('stats-frames-inserted', formatSampleCount(stats.correction.framesInserted),
        stats.correction.framesInserted > 0 ? 'warning' : '');
    updateStatsValueWithClass('stats-dropped-overflow', formatSampleCount(stats.throughput.samplesDroppedOverflow),
        stats.throughput.samplesDroppedOverflow > 0 ? 'bad' : '');

    // Clock Sync
    const clockDot = document.getElementById('stats-clock-dot');
    const clockStatus = document.getElementById('stats-clock-status');
    if (clockDot && clockStatus) {
        clockDot.className = 'sync-dot ' + (stats.clockSync.isSynchronized ? '' :
            (stats.clockSync.measurementCount > 0 ? 'syncing' : 'not-synced'));
        clockStatus.className = stats.clockSync.isSynchronized ? 'good' : 'warning';
        clockStatus.textContent = stats.clockSync.isSynchronized ? t('stats.synchronized') :
            (stats.clockSync.measurementCount > 0 ? t('stats.syncing') : t('stats.not_synced'));
    }
    updateStatsValue('stats-clock-offset', formatMs(stats.clockSync.clockOffsetMs));
    updateStatsValue('stats-uncertainty', formatMs(stats.clockSync.uncertaintyMs));
    updateStatsValueWithClass('stats-drift-rate',
        `${stats.clockSync.driftRatePpm.toFixed(1)} ppm ${stats.clockSync.isDriftReliable ? '' : t('stats.unstable')}`,
        stats.clockSync.isDriftReliable ? '' : 'muted');
    updateStatsValue('stats-measurements', formatCount(stats.clockSync.measurementCount));
    updateStatsValue('stats-output-latency', `${stats.clockSync.outputLatencyMs}ms`);
    updateStatsValue('stats-static-delay', `${stats.clockSync.staticDelayMs}ms`);
    updateStatsValueWithClass('stats-timing-source',
        getTimingSourceLabel(stats.clockSync.timingSource),
        getTimingSourceClass(stats.clockSync.timingSource));

    // Throughput
    updateStatsValue('stats-samples-written', formatSampleCount(stats.throughput.samplesWritten));
    updateStatsValue('stats-samples-read', formatSampleCount(stats.throughput.samplesRead));

    // Buffer Diagnostics
    updateStatsValueWithClass('stats-diag-state', serverText(stats.diagnostics.state), getBufferStateClass(stats.diagnostics.state));
    updateStatsValue('stats-fill-level', `${stats.diagnostics.fillPercent}%`);
    updateStatsValue('stats-pipeline-state', t('players.state.' + stats.diagnostics.pipelineState));
    updateStatsValueWithClass('stats-has-received',
        stats.diagnostics.hasReceivedSamples ? t('common.yes') : t('common.no'),
        stats.diagnostics.hasReceivedSamples ? 'good' : 'warning');
    updateStatsValueWithClass('stats-diag-dropped', formatSampleCount(stats.diagnostics.droppedOverflow),
        stats.diagnostics.droppedOverflow > 0 ? 'bad' : 'good');
    updateStatsValue('stats-smoothed-sync', formatUs(stats.diagnostics.smoothedSyncErrorUs));
}

// Helper to update a stats value by ID
function updateStatsValue(id, value) {
    const el = document.getElementById(id);
    if (el) el.textContent = value;
}

// Helper to update a stats value and its CSS class
function updateStatsValueWithClass(id, value, className) {
    const el = document.getElementById(id);
    if (el) {
        el.textContent = value;
        el.className = 'stats-value ' + className;
    }
}

// Stats helper functions
function formatMs(ms) {
    if (Math.abs(ms) < 0.01) return '0.00ms';
    return (ms >= 0 ? '+' : '') + ms.toFixed(2) + 'ms';
}

function formatCount(count) {
    return count.toLocaleString(language);
}

function formatSampleCount(count) {
    if (count >= 1e9) return (count / 1e9).toFixed(2) + 'B';
    if (count >= 1e6) return (count / 1e6).toFixed(2) + 'M';
    if (count >= 1e3) return (count / 1e3).toFixed(1) + 'K';
    return count.toString();
}

function getSyncErrorClass(errorMs) {
    const absError = Math.abs(errorMs);
    if (absError < 5) return 'good';
    if (absError < 20) return 'warning';
    return 'bad';
}

function getCorrectionModeClass(mode) {
    switch (mode) {
        case 'None': return 'good';
        case 'Dropping': return 'warning';
        case 'Inserting': return 'warning';
        default: return '';
    }
}

function getBufferStateClass(state) {
    if (state === 'Playing') return 'good';
    if (state === 'Empty') return 'muted';
    if (state.includes('Waiting') || state.includes('Buffered')) return 'warning';
    if (state.includes('Stalled') || state.includes('dropping')) return 'bad';
    return '';
}

function formatUs(us) {
    if (Math.abs(us) < 1000) return us.toFixed(0) + 'us';
    return (us / 1000).toFixed(2) + 'ms';
}

// Timing source helpers
function getTimingSourceLabel(source) {
    switch (source) {
        case 'audio-clock': return t('stats.source_audio');
        case 'monotonic': return t('stats.source_monotonic');
        case 'wall-clock': return t('stats.source_wall');
        default: return source || t('common.unknown');
    }
}

function getTimingSourceClass(source) {
    switch (source) {
        case 'audio-clock': return 'good';      // Best - hardware timing
        case 'monotonic': return 'warning';     // Fallback - filtered system timer
        case 'wall-clock': return 'bad';        // Worst - unstable, VM-vulnerable
        default: return 'muted';
    }
}

// Hero section update logic
function updateHeroSection(stats) {
    const indicator = document.getElementById('stats-hero-indicator');
    const label = document.getElementById('stats-hero-label');
    const detail = document.getElementById('stats-hero-detail');
    const heroSync = document.getElementById('stats-hero-sync');
    const heroBuffer = document.getElementById('stats-hero-buffer');
    const heroTiming = document.getElementById('stats-hero-timing');

    if (!indicator || !label) return;

    // Determine overall health based on key metrics
    // Use smoothed sync error (what actually drives corrections)
    const smoothedSyncMs = stats.diagnostics.smoothedSyncErrorUs / 1000;
    const syncError = Math.abs(smoothedSyncMs);
    const isPlaying = stats.sync.isPlaybackActive;
    const isSynced = stats.clockSync.isSynchronized;
    const hasUnderruns = stats.buffer.underruns > 0;
    const hasOverflow = stats.throughput.samplesDroppedOverflow > 0;
    const correctionMode = stats.correction.mode;
    const timingSource = stats.clockSync.timingSource;

    let health = 'good';
    let healthLabel = t('stats.healthy');
    let healthDetail = '';

    if (!isPlaying) {
        health = 'idle';
        healthLabel = t('stats.idle');
        healthDetail = t('stats.idle_text');
    } else if (!isSynced) {
        health = 'warning';
        healthLabel = t('stats.clock_syncing');
        healthDetail = t('stats.clock_syncing_text');
    } else if (syncError > 50) {
        health = 'bad';
        healthLabel = t('stats.out_of_sync');
        healthDetail = t('stats.sync_error_value', { value: formatMs(smoothedSyncMs) });
    } else if (hasOverflow) {
        health = 'bad';
        healthLabel = t('stats.overflow');
        healthDetail = t('stats.overflow_text');
    } else if (hasUnderruns) {
        health = 'warning';
        healthLabel = t('stats.underruns');
        healthDetail = t('stats.underruns_text');
    } else if (correctionMode !== 'None') {
        health = 'warning';
        healthLabel = t('stats.correcting');
        healthDetail = correctionMode === 'Dropping' ? t('stats.dropping_text') : t('stats.inserting_text');
    } else if (syncError > 15) {
        health = 'warning';
        healthLabel = t('stats.drifting');
        healthDetail = t('stats.sync_error_value', { value: formatMs(smoothedSyncMs) });
    } else if (timingSource === 'wall-clock') {
        health = 'warning';
        healthLabel = t('stats.degraded');
        healthDetail = t('stats.degraded_text');
    }

    // Update hero indicator
    indicator.className = 'stats-hero-indicator ' + health;
    label.textContent = healthLabel;
    label.className = 'stats-hero-label ' + health;
    detail.textContent = healthDetail;

    // Update quick metrics
    if (heroSync) {
        heroSync.textContent = formatMs(smoothedSyncMs);
        heroSync.className = 'stats-hero-metric-value ' + getSyncErrorClass(smoothedSyncMs);
    }
    if (heroBuffer) {
        heroBuffer.textContent = `${stats.buffer.bufferedMs}ms`;
        heroBuffer.className = 'stats-hero-metric-value';
    }
    if (heroTiming) {
        heroTiming.textContent = getTimingSourceLabel(timingSource);
        heroTiming.className = 'stats-hero-metric-value ' + getTimingSourceClass(timingSource);
    }
}

// ============================================
// CUSTOM SINKS MANAGEMENT
// ============================================

// State
let customSinks = {};


// Refresh custom sinks list
async function refreshSinks() {
    const container = document.getElementById('customSinksContainer');
    if (!container) return;

    try {
        const response = await fetch('./api/sinks');
        if (!response.ok) throw new Error('Failed to fetch sinks');

        const data = await response.json();
        customSinks = {};
        (data.sinks || []).forEach(s => {
            customSinks[s.name] = s;
        });

        renderSinks();
    } catch (error) {
        console.error('Error refreshing sinks:', error);
        container.innerHTML = `<div class="text-center py-3 text-danger">
            <i class="fas fa-exclamation-circle me-2"></i>${th('zones.load_failed')}
        </div>`;
    }
}

// Render sink cards
function renderSinks() {
    const container = document.getElementById('customSinksContainer');
    if (!container) return;
    const sinkNames = Object.keys(customSinks);

    if (sinkNames.length === 0) {
        container.innerHTML = `
            <div class="empty-state">
                <i class="fas fa-layer-group"></i>
                <h2>${th('zones.none_title')}</h2>
                <p>${th('zones.none_text')}</p>
            </div>
        `;
        return;
    }

    container.innerHTML = '<div class="panel-grid">' + sinkNames.map(name => {
        const sink = customSinks[name];
        const id = escapeJsAttr(name);
        const isLoaded = sink.state === 'Loaded';

        return `
            <article class="panel">
                <div class="panel-head">
                    <h2 title="${escapeAttr(sink.name)}">${escapeHtml(sink.description || sink.name)}</h2>
                    <button type="button" class="icon-button" id="sink-test-btn-${escapeAttr(name)}" onclick="playTestToneForSink('${id}')"
                            title="${th('common.test_tone')}" aria-label="${th('zones.test_tone', { name })}" ${isLoaded ? '' : 'disabled'}>
                        <i class="fas fa-volume-up" aria-hidden="true"></i>
                    </button>
                    <div class="dropdown">
                        <button type="button" class="icon-button" data-bs-toggle="dropdown" aria-expanded="false" aria-label="${th('common.more_actions', { name })}">
                            <i class="fas fa-ellipsis-vertical" aria-hidden="true"></i>
                        </button>
                        <ul class="dropdown-menu dropdown-menu-end">
                            <li><button type="button" class="dropdown-item" onclick="editSink('${id}')">${th('common.edit')}</button></li>
                            <li><button type="button" class="dropdown-item" onclick="reloadSink('${id}')">${th('zones.reload')}</button></li>
                            <li><hr class="dropdown-divider"></li>
                            <li><button type="button" class="dropdown-item text-danger" onclick="deleteSink('${id}')">${th('common.delete')}</button></li>
                        </ul>
                    </div>
                </div>
                <div class="${isLoaded ? 'text-muted' : 'text-danger'}">${th('zones.type.' + sink.type)}, ${th('zones.state.' + sink.state)}</div>

                        ${sink.slaves && sink.slaves.length > 0 ? `
                            <div class="mt-2">
                                <small class="text-muted d-block mb-1"><i class="fas fa-link me-1"></i>${th('zones.combined_outputs')}</small>
                                <div class="d-flex flex-wrap gap-1">
                                    ${sink.slaves.map(s => `<span class="sink-device-badge">${escapeHtml(getDeviceDisplayName(s))}</span>`).join('')}
                                </div>
                            </div>
                        ` : ''}

                ${sink.masterSink ? `<div class="text-muted small mb-2">${escapeHtml(t('zones.from', {
                    name: getDeviceDisplayName(sink.masterSink),
                    channels: (sink.channelMappings ?? []).map(mapping => formatChannelName(mapping.masterChannel)).join(', ')
                }))}</div>` : ''}
                ${sink.errorMessage ? `<div class="panel-note">${escapeHtml(serverText(sink.errorMessage))}</div>` : ''}
                ${isLoaded ? `
                    <div class="player-volume">
                        <i class="fas fa-volume-up text-muted" aria-hidden="true"></i>
                        <input type="range" class="form-range" min="0" max="100" step="1" id="sink-vol-${escapeAttr(name)}" value="${sink.volume ?? 100}"
                               aria-label="${th('common.volume_of', { name })}"
                               oninput="onSinkVolumeInput(this, '${id}')" onchange="setSinkVolume('${id}', this.value)">
                        <span class="volume-display" id="sink-vol-label-${escapeAttr(name)}">${sink.volume ?? 100}%</span>
                    </div>
                ` : ''}
            </article>
        `;
    }).join('') + '</div>';
}

function onSinkVolumeInput(slider, name) {
    const label = document.getElementById(`sink-vol-label-${name}`);
    if (label) label.textContent = `${slider.value}%`;
}

const _sinkVolumeTimers = {};

async function setSinkVolume(name, value) {
    clearTimeout(_sinkVolumeTimers[name]);
    _sinkVolumeTimers[name] = setTimeout(async () => {
        const volume = parseInt(value, 10);
        try {
            const resp = await fetch(`./api/sinks/${encodeURIComponent(name)}/volume`, {
                method: 'PUT',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ volume })
            });
            if (!resp.ok) {
                const err = await resp.json().catch(() => ({}));
                console.error('Failed to set sink volume:', err);
            } else {
                // Update local state so re-render keeps value
                if (customSinks[name]) customSinks[name].volume = volume;
            }
        } catch (e) {
            console.error('Error setting sink volume:', e);
        }
    }, 300);
}

function getSinkStateBadgeClass(state) {
    const stateMap = {
        'Loaded': 'success',
        'Loading': 'info',
        'Error': 'danger',
        'Created': 'secondary',
        'Unloading': 'warning'
    };
    return stateMap[state] || 'secondary';
}

// Track if we're editing an existing sink
let editingCombineSink = null;
let editingRemapSink = null;

// Autofill stops for a field once the user types in it, until the modal is reopened
let remapNameEdited = false;
let remapDescEdited = false;

// Labels the master-device dropdown's entries; rebuilt whenever the dropdown is populated
// so generated names carry the same "(card N)" suffix the user sees.
let remapMasterLabel = (device) => device.alias || device.name;

// Called from the name/description inputs' oninput handlers
function markRemapFieldEdited(field) {
    if (field === 'name') remapNameEdited = true;
    else if (field === 'desc') remapDescEdited = true;
}

// Currently selected master channels, in output order (one entry in mono mode)
function getSelectedRemapChannels() {
    if (document.getElementById('outputModeMono')?.checked) {
        return [document.getElementById('monoChannel')?.value];
    }
    return [
        document.getElementById('leftChannel')?.value,
        document.getElementById('rightChannel')?.value
    ];
}

// Regenerate the default name/description from the current master device and channels,
// leaving alone whichever fields the user has already typed in.
function autofillRemapSinkNaming() {
    if (editingRemapSink) return;
    if (remapNameEdited && remapDescEdited) return;

    const masterSelect = document.getElementById('remapMasterDevice');
    const master = devices.find(d => d.id === masterSelect?.value);
    if (!master) return;

    // Sink names share one PulseAudio namespace with hardware sinks
    const taken = [...Object.keys(customSinks), ...devices.map(d => d.id)];
    const defaults = buildRemapSinkDefaults(
        remapMasterLabel(master),
        getSelectedRemapChannels(),
        taken
    );
    if (!defaults.name) return;

    if (!remapNameEdited) document.getElementById('remapSinkName').value = defaults.name;
    if (!remapDescEdited) document.getElementById('remapSinkDesc').value = defaults.description;
}

// Cached modal instances to avoid creating duplicates
let combineSinkModalInstance = null;
let remapSinkModalInstance = null;
let importSinksModalInstance = null;

// Open Combine Sink Modal (editData is optional - if provided, we're editing)
function openCombineSinkModal(editData = null) {
    // Track if editing
    editingCombineSink = editData;

    // Update modal title based on mode
    const modalTitle = document.querySelector('#combineSinkModal .modal-title');
    if (modalTitle) {
        modalTitle.textContent = editData ? t('zones.combine_edit') : t('zones.combine_create');
    }

    // Update button text
    const createBtn = document.querySelector('#combineSinkModal .btn-primary');
    if (createBtn) {
        createBtn.textContent = editData ? t('common.save_changes') : t('zones.create');
    }

    // Fill form with existing data or reset
    const nameInput = document.getElementById('combineSinkName');
    nameInput.value = editData ? editData.name : '';
    nameInput.disabled = !!editData; // Disable name field when editing, enable for create
    document.getElementById('combineSinkDesc').value = editData?.description || '';

    // Populate device list (exclude hidden devices, but include current slaves even if hidden)
    const deviceList = document.getElementById('combineDeviceList');
    const selectedSlaves = editData?.slaves || [];
    const eligibleDevices = devices.filter(d => !d.hidden || selectedSlaves.includes(d.id));
    if (eligibleDevices.length === 0) {
        deviceList.innerHTML = '<div class="text-center py-2 text-muted">' + th('zones.no_outputs') + '</div>';
    } else {
        deviceList.innerHTML = eligibleDevices.map(d => {
            const hiddenNote = d.hidden ? ' <span class="badge bg-secondary ms-1">' + th('zones.hidden') + '</span>' : '';
            return `
            <div class="form-check device-checkbox-item">
                <input class="form-check-input" type="checkbox" value="${escapeHtml(d.id)}" id="combine-${escapeHtml(d.id)}"
                    ${selectedSlaves.includes(d.id) ? 'checked' : ''}>
                <label class="form-check-label" for="combine-${escapeHtml(d.id)}">
                    ${escapeHtml(d.alias || d.name)}
                    ${d.isDefault ? '<span class="badge bg-primary ms-1">' + th('zones.default') + '</span>' : ''}${hiddenNote}
                </label>
            </div>
        `}).join('');
    }

    // Get or create modal instance (avoid creating duplicates)
    const modalEl = document.getElementById('combineSinkModal');
    if (!combineSinkModalInstance) {
        combineSinkModalInstance = new bootstrap.Modal(modalEl);
        // Set up the hidden event handler once
        modalEl.addEventListener('hidden.bs.modal', () => {
            editingCombineSink = null; // Clear edit state
        });
    }
    combineSinkModalInstance.show();
}

// Open Remap Sink Modal (editData is optional - if provided, we're editing)
function openRemapSinkModal(editData = null) {
    // Track if editing
    editingRemapSink = editData;

    // A fresh create starts with both fields eligible for autofill again
    remapNameEdited = false;
    remapDescEdited = false;

    // Update modal title based on mode
    const modalTitle = document.querySelector('#remapSinkModal .modal-title');
    if (modalTitle) {
        modalTitle.textContent = editData ? t('zones.remap_edit') : t('zones.remap_create');
    }

    // Update button text
    const createBtn = document.querySelector('#remapSinkModal .btn-primary');
    if (createBtn) {
        createBtn.textContent = editData ? t('common.save_changes') : t('zones.create');
    }

    // Fill form with existing data or reset
    const nameInput = document.getElementById('remapSinkName');
    nameInput.value = editData ? editData.name : '';
    nameInput.disabled = !!editData; // Disable name field when editing, enable for create
    document.getElementById('remapSinkDesc').value = editData?.description || '';

    // Populate master device dropdown:
    // - Exclude remap sinks (they can't be masters of other remap sinks)
    // - Exclude hidden devices (manually hidden via wizard)
    // - But when editing, include the current masterSink even if hidden (so edit always works)
    const masterSelect = document.getElementById('remapMasterDevice');
    const currentMaster = editData?.masterSink;
    const eligibleDevices = devices.filter(d => {
        if (d.sinkType === 'Remap') return false;
        if (d.hidden && d.id !== currentMaster) return false;
        return true;
    });
    remapMasterLabel = makeCardDisambiguator(
        eligibleDevices,
        d => d.alias || d.name,
        d => d.cardIndex
    );
    masterSelect.innerHTML = `<option value="">${th('common.select_device')}</option>` +
        eligibleDevices.map(d => {
            const label = t('common.with_channels', { name: remapMasterLabel(d), count: d.maxChannels }) + (d.hidden ? t('players.suffix_hidden') : '');
            return `<option value="${escapeHtml(d.id)}">${escapeHtml(label)}</option>`;
        }).join('');

    // Set master device if editing
    if (currentMaster) {
        masterSelect.value = currentMaster;
    }

    // Determine output mode from channel mappings (mono if single 'mono' output channel)
    const isMono = editData?.channelMappings?.length === 1 &&
                   editData.channelMappings[0].outputChannel === 'mono';

    // Set output mode toggle
    document.getElementById('outputModeMono').checked = isMono;
    document.getElementById('outputModeStereo').checked = !isMono;

    updateChannelPicker();
    updateBasicRemaps();

    // Set channel mappings if editing
    if (editData?.channelMappings) {
        if (isMono) {
            const monoMapping = editData.channelMappings[0];
            if (monoMapping) {
                document.getElementById('monoChannel').value = monoMapping.masterChannel;
            }
        } else if (editData.channelMappings.length >= 2) {
            const leftMapping = editData.channelMappings.find(m => m.outputChannel === 'front-left');
            const rightMapping = editData.channelMappings.find(m => m.outputChannel === 'front-right');
            if (leftMapping) {
                document.getElementById('leftChannel').value = leftMapping.masterChannel;
            }
            if (rightMapping) {
                document.getElementById('rightChannel').value = rightMapping.masterChannel;
            }
        }
    }

    // Get or create modal instance (avoid creating duplicates)
    const modalEl = document.getElementById('remapSinkModal');
    if (!remapSinkModalInstance) {
        remapSinkModalInstance = new bootstrap.Modal(modalEl);
        // Set up the hidden event handler once
        modalEl.addEventListener('hidden.bs.modal', () => {
            editingRemapSink = null; // Clear edit state
        });
    }
    remapSinkModalInstance.show();
}

function updateBasicRemaps() {
    const id = document.getElementById('remapMasterDevice').value;
    const master = devices.find(d => d.id === id);
    const pairs = master && !editingRemapSink
        ? basicRemapPairs(master, remapMasterLabel(master), Object.values(customSinks), devices)
        : [];
    renderBasicRemaps(document.getElementById('basicRemaps'), pairs, async created => {
        for (const sink of created) customSinks[sink.name] = sink;
        autofillRemapSinkNaming();
        await refreshSinks();
        await refreshDevices();
    });
}

// Update channel picker based on selected master device and output mode
function updateChannelPicker() {
    const masterSelect = document.getElementById('remapMasterDevice');
    const channelPicker = document.getElementById('channelPicker');
    const isMono = document.getElementById('outputModeMono').checked;

    // Get channel count from selected device
    const selectedDevice = devices.find(d => d.id === masterSelect.value);
    const channelCount = selectedDevice ? selectedDevice.maxChannels : 2;

    // Build channel options based on channel count
    let channelOptions = [];
    if (channelCount >= 8) {
        channelOptions = [
            { value: 'front-left', label: t('channels.front_left') },
            { value: 'front-right', label: t('channels.front_right') },
            { value: 'front-center', label: t('channels.front_center') },
            { value: 'lfe', label: t('channels.subwoofer') },
            { value: 'rear-left', label: t('channels.rear_left') },
            { value: 'rear-right', label: t('channels.rear_right') },
            { value: 'side-left', label: t('channels.side_left') },
            { value: 'side-right', label: t('channels.side_right') }
        ];
    } else if (channelCount >= 6) {
        channelOptions = [
            { value: 'front-left', label: t('channels.front_left') },
            { value: 'front-right', label: t('channels.front_right') },
            { value: 'front-center', label: t('channels.front_center') },
            { value: 'lfe', label: t('channels.subwoofer') },
            { value: 'rear-left', label: t('channels.rear_left') },
            { value: 'rear-right', label: t('channels.rear_right') }
        ];
    } else {
        channelOptions = [
            { value: 'front-left', label: t('channels.front_left') },
            { value: 'front-right', label: t('channels.front_right') }
        ];
    }

    const optionsHtml = channelOptions.map(ch =>
        `<option value="${ch.value}">${ch.label}</option>`
    ).join('');

    if (isMono) {
        // Mono mode: single channel picker
        channelPicker.innerHTML = `
            <div class="channel-pair mb-2">
                <span class="output-label">${th('zones.output')}</span>
                <select class="form-select form-select-sm channel-select" id="monoChannel"
                        onchange="autofillRemapSinkNaming()">
                    ${optionsHtml}
                </select>
                <button class="btn btn-outline-primary btn-sm ms-2"
                        id="monoChannelTestBtn"
                        onclick="playChannelTestTone('mono')"
                        title="${th('common.test_tone')}">
                    <i class="fas fa-volume-up"></i>
                </button>
            </div>
        `;
        document.getElementById('monoChannel').value = 'front-left';
    } else {
        // Stereo mode: left and right channel pickers
        channelPicker.innerHTML = `
            <div class="channel-pair mb-2">
                <span class="output-label">${th('zones.left_output')}</span>
                <select class="form-select form-select-sm channel-select" id="leftChannel"
                        onchange="autofillRemapSinkNaming()">
                    ${optionsHtml}
                </select>
                <button class="btn btn-outline-primary btn-sm ms-2"
                        id="leftChannelTestBtn"
                        onclick="playChannelTestTone('left')"
                        title="${th('common.test_tone')}">
                    <i class="fas fa-volume-up"></i>
                </button>
            </div>
            <div class="channel-pair mb-2">
                <span class="output-label">${th('zones.right_output')}</span>
                <select class="form-select form-select-sm channel-select" id="rightChannel"
                        onchange="autofillRemapSinkNaming()">
                    ${optionsHtml}
                </select>
                <button class="btn btn-outline-primary btn-sm ms-2"
                        id="rightChannelTestBtn"
                        onclick="playChannelTestTone('right')"
                        title="${th('common.test_tone')}">
                    <i class="fas fa-volume-up"></i>
                </button>
            </div>
        `;
        document.getElementById('leftChannel').value = 'front-left';
        document.getElementById('rightChannel').value = 'front-right';
    }

    autofillRemapSinkNaming();
}

// Create or update combine sink
async function createCombineSink() {
    const name = document.getElementById('combineSinkName').value.trim();
    const description = document.getElementById('combineSinkDesc').value.trim();
    const checkboxes = document.querySelectorAll('#combineDeviceList input:checked');
    const slaves = Array.from(checkboxes).map(cb => cb.value);
    const isEditing = !!editingCombineSink;

    if (!name) {
        showAlert(t('zones.enter_name'), 'warning');
        return;
    }

    if (slaves.length < 2) {
        showAlert(t('zones.select_two'), 'warning');
        return;
    }

    try {
        // If editing, delete the old sink first
        if (isEditing) {
            const deleteResponse = await fetch(`./api/sinks/${encodeURIComponent(name)}`, {
                method: 'DELETE'
            });
            if (!deleteResponse.ok) {
                const error = await deleteResponse.json();
                throw new Error(serverText(error.message) || t('zones.replace_failed'));
            }
        }

        // Create the sink (new or recreated with updates)
        const response = await fetch('./api/sinks/combine', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ name, description: description || null, slaves })
        });

        if (!response.ok) {
            const error = await response.json();
            throw new Error(serverText(error.message) || t('zones.create_failed'));
        }

        if (combineSinkModalInstance) {
            combineSinkModalInstance.hide();
        }
        await refreshSinks();
        await refreshDevices(); // Custom sink should now appear in device list
        showAlert(t(isEditing ? 'zones.updated' : 'zones.created', { name }), 'success');
    } catch (error) {
        showAlert(error.message, 'danger');
    }
}

// Create or update remap sink
async function createRemapSink() {
    const name = document.getElementById('remapSinkName').value.trim();
    const description = document.getElementById('remapSinkDesc').value.trim();
    const masterSink = document.getElementById('remapMasterDevice').value;
    const isMono = document.getElementById('outputModeMono').checked;
    const isEditing = !!editingRemapSink;

    if (!name) {
        showAlert(t('zones.enter_name'), 'warning');
        return;
    }

    if (!masterSink) {
        showAlert(t('zones.select_master'), 'warning');
        return;
    }

    // Build channel mappings based on output mode
    let channelMappings;
    let channels;
    if (isMono) {
        const monoChannel = document.getElementById('monoChannel').value;
        channelMappings = [
            { outputChannel: 'mono', masterChannel: monoChannel }
        ];
        channels = 1;
    } else {
        const leftChannel = document.getElementById('leftChannel').value;
        const rightChannel = document.getElementById('rightChannel').value;
        channelMappings = [
            { outputChannel: 'front-left', masterChannel: leftChannel },
            { outputChannel: 'front-right', masterChannel: rightChannel }
        ];
        channels = 2;
    }

    try {
        // If editing, delete the old sink first
        if (isEditing) {
            const deleteResponse = await fetch(`./api/sinks/${encodeURIComponent(name)}`, {
                method: 'DELETE'
            });
            if (!deleteResponse.ok) {
                const error = await deleteResponse.json();
                throw new Error(serverText(error.message) || t('zones.replace_failed'));
            }
        }

        // Create the sink (new or recreated with updates)
        // PulseAudio downmixes at the mono sink. Keep routing to the master one-to-one.
        const response = await fetch('./api/sinks/remap', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
                name,
                description: description || null,
                masterSink,
                channels,
                channelMappings,
                remix: false
            })
        });

        if (!response.ok) {
            const error = await response.json();
            throw new Error(serverText(error.message) || t('zones.create_failed'));
        }

        if (remapSinkModalInstance) {
            remapSinkModalInstance.hide();
        }
        await refreshSinks();
        await refreshDevices(); // Custom sink should now appear in device list
        showAlert(t(isEditing ? 'zones.updated' : 'zones.created', { name }), 'success');
    } catch (error) {
        showAlert(error.message, 'danger');
    }
}

// Delete sink
async function deleteSink(name) {
    if (!await showConfirm(t('zones.delete_title'), t('zones.delete_confirm', { name }), t('common.delete'), 'btn-danger')) return;

    try {
        const response = await fetch(`./api/sinks/${encodeURIComponent(name)}`, {
            method: 'DELETE'
        });

        if (!response.ok) {
            const error = await response.json();
            throw new Error(serverText(error.message) || t('zones.delete_failed'));
        }

        await refreshSinks();
        await refreshDevices();
        showAlert(t('zones.deleted', { name }), 'success');
    } catch (error) {
        showAlert(error.message, 'danger');
    }
}

// Reload sink
async function reloadSink(name) {
    try {
        const response = await fetch(`./api/sinks/${encodeURIComponent(name)}/reload`, {
            method: 'POST'
        });

        if (!response.ok) {
            const error = await response.json();
            throw new Error(serverText(error.message) || t('zones.reload_failed'));
        }

        await refreshSinks();
        showAlert(t('zones.reloaded', { name }), 'success');
    } catch (error) {
        showAlert(error.message, 'danger');
    }
}

// Edit sink - opens the appropriate modal pre-filled with existing values
function editSink(name) {
    const sink = customSinks[name];
    if (!sink) {
        showAlert(t('zones.not_found', { name }), 'warning');
        return;
    }

    if (sink.type === 'Combine') {
        openCombineSinkModal(sink);
    } else if (sink.type === 'Remap') {
        openRemapSinkModal(sink);
    } else {
        showAlert(t('zones.unknown_type', { type: sink.type }), 'warning');
    }
}

// Play test tone for custom sink
async function playTestToneForSink(name) {
    const btn = document.getElementById(`sink-test-btn-${name}`);
    if (!btn) return;

    const originalContent = btn.innerHTML;
    btn.innerHTML = '<i class="fas fa-spinner fa-spin"></i>';
    btn.disabled = true;

    try {
        const response = await fetch(`./api/sinks/${encodeURIComponent(name)}/test-tone`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ frequencyHz: 1000, durationMs: 1500 })
        });

        if (!response.ok) {
            const error = await response.json();
            throw new Error(serverText(error.message) || t('common.tone_failed'));
        }
    } catch (error) {
        showAlert(t('common.tone_failed_because', { error: error.message }), 'danger');
    } finally {
        btn.innerHTML = originalContent;
        btn.disabled = false;
    }
}

// Play test tone for a specific channel in remap sink modal
async function playChannelTestTone(channel) {
    const masterSelect = document.getElementById('remapMasterDevice');
    let channelSelect, btn;

    if (channel === 'mono') {
        channelSelect = document.getElementById('monoChannel');
        btn = document.getElementById('monoChannelTestBtn');
    } else {
        channelSelect = document.getElementById(channel === 'left' ? 'leftChannel' : 'rightChannel');
        btn = document.getElementById(channel === 'left' ? 'leftChannelTestBtn' : 'rightChannelTestBtn');
    }

    if (!masterSelect.value) {
        showAlert(t('zones.master_first'), 'warning');
        return;
    }

    if (!btn) return;

    const originalContent = btn.innerHTML;
    btn.innerHTML = '<i class="fas fa-spinner fa-spin"></i>';
    btn.disabled = true;
    btn.classList.add('playing');

    try {
        const response = await fetch(`./api/devices/${encodeURIComponent(masterSelect.value)}/test-tone`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
                frequencyHz: 1000,
                durationMs: 1500,
                channelName: channelSelect.value
            })
        });

        if (!response.ok) {
            const error = await response.json();
            throw new Error(serverText(error.message) || t('common.tone_failed'));
        }
    } catch (error) {
        showAlert(t('common.tone_failed_because', { error: error.message }), 'danger');
    } finally {
        btn.innerHTML = originalContent;
        btn.disabled = false;
        btn.classList.remove('playing');
    }
}

// Open import modal
async function openImportModal() {
    const list = document.getElementById('importSinksList');
    const empty = document.getElementById('importEmpty');
    const unavailable = document.getElementById('importUnavailable');
    const importBtn = document.getElementById('importBtn');

    // Reset state
    list.innerHTML = '<div class="text-center py-3"><i class="fas fa-spinner fa-spin"></i> ' + th('zones.import_scanning') + '</div>';
    list.classList.remove('d-none');
    empty.classList.add('d-none');
    unavailable.classList.add('d-none');
    importBtn.disabled = false;

    // Get or create cached modal instance
    const modalEl = document.getElementById('importSinksModal');
    if (!importSinksModalInstance) {
        importSinksModalInstance = new bootstrap.Modal(modalEl);
    }
    importSinksModalInstance.show();

    try {
        const response = await fetch('./api/sinks/import/scan');
        const data = await response.json();

        if (data.found === 0) {
            list.classList.add('d-none');
            empty.classList.remove('d-none');
            importBtn.disabled = true;
            return;
        }

        list.innerHTML = data.sinks.map(sink => `
            <div class="form-check border-bottom py-2">
                <input class="form-check-input" type="checkbox"
                       value="${sink.lineNumber}" id="import-${sink.lineNumber}">
                <label class="form-check-label w-100" for="import-${sink.lineNumber}">
                    <div class="d-flex justify-content-between">
                        <strong>${escapeHtml(sink.name)}</strong>
                        <span class="badge ${sink.type === 'Combine' ? 'bg-info' : 'bg-secondary'}">${th('zones.type.' + sink.type)}</span>
                    </div>
                    ${sink.description ? `<small class="text-muted">${escapeHtml(sink.description)}</small><br>` : ''}
                    <code class="small text-muted">${escapeHtml(sink.preview)}</code>
                </label>
            </div>
        `).join('');
    } catch (error) {
        list.classList.add('d-none');
        unavailable.classList.remove('d-none');
        importBtn.disabled = true;
    }
}

// Import selected sinks
async function importSelectedSinks() {
    const checkboxes = document.querySelectorAll('#importSinksList input:checked');
    const lineNumbers = Array.from(checkboxes).map(cb => parseInt(cb.value));

    if (lineNumbers.length === 0) {
        showAlert(t('zones.import_select'), 'warning');
        return;
    }

    // Disable button during import to prevent double-click
    const importBtn = document.getElementById('importBtn');
    importBtn.disabled = true;

    try {
        const response = await fetch('./api/sinks/import', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ lineNumbers })
        });

        const result = await response.json();

        if (result.imported && result.imported.length > 0) {
            showAlert(t('zones.imported', { names: result.imported.join(', ') }), 'success');
        }
        if (result.errors && result.errors.length > 0) {
            showAlert(t('zones.import_errors', { errors: result.errors.join('; ') }), 'warning');
        }

        // Refresh before hiding modal to avoid race condition
        await refreshSinks();
        await refreshDevices();
        if (importSinksModalInstance) {
            importSinksModalInstance.hide();
        }
    } catch (error) {
        showAlert(error.message, 'danger');
    } finally {
        importBtn.disabled = false;
    }
}

// ============================================
// SOUND CARDS CONFIGURATION
// ============================================

let soundCards = [];
let soundCardDevices = []; // Devices associated with sound cards
let expandedDeviceState = null; // Track which device accordion is expanded (single value - only one at a time)



// The name field sits inside the button that folds the card, so its keys must not reach that button.
function handleAliasKeydown(event, input) {
    event.stopPropagation();
    if (event.key === 'Enter') {
        event.preventDefault();
        input.blur();
    }
}

// Handle clicks on accordion header - manually toggle, but not when clicking alias input
function handleDeviceAccordionClick(event, targetId) {
    // Don't toggle if clicking on alias input (or inside it)
    // Also check activeElement for keyboard-triggered clicks (spacebar on button while input focused)
    const activeEl = document.activeElement;
    if (event.target.closest('.device-header-label') ||
        (activeEl && activeEl.classList.contains('device-header-alias'))) {
        event.stopPropagation();
        return;
    }

    // Manually toggle the Bootstrap collapse and update button state
    const collapse = document.getElementById(targetId);
    const button = event.currentTarget;
    if (collapse && button) {
        const isCurrentlyExpanded = collapse.classList.contains('show');
        const bsCollapse = bootstrap.Collapse.getOrCreateInstance(collapse);
        bsCollapse.toggle();
        // Update button's collapsed class for styling
        button.classList.toggle('collapsed', isCurrentlyExpanded);
    }
}

// Handle keydown on accordion button - block spacebar from toggling when typing in alias
function handleDeviceAccordionKeydown(event) {
    // If the event originated from the alias input, block spacebar from activating the button
    if (event.target.classList.contains('device-header-alias')) {
        if (event.key === ' ' || event.key === 'Spacebar') {
            // Stop the button from receiving this as an activation
            event.stopImmediatePropagation();
            // Don't preventDefault - let the space character be typed in the input
        }
        // Block Enter from activating the button (handleAliasKeydown handles Enter for saving)
        if (event.key === 'Enter') {
            event.stopImmediatePropagation();
        }
    }
}

async function saveDeviceAlias(input) {
    try {
        const response = await fetch(`./api/devices/${encodeURIComponent(input.dataset.deviceId)}/alias`, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ alias: input.value.trim() || null })
        });
        if (!response.ok) throw new Error(serverText((await response.json()).message) || t('cards.alias_failed'));
        // The players and zones show the new name, too
        await refreshDevices();
    } catch (error) {
        console.error('Failed to save the name of a sound card:', error);
        showAlert(error.message, 'danger');
    }
}

// Load sound cards and their associated devices from API
async function loadSoundCards() {
    const container = document.getElementById('soundCardsContainer');

    // Save expanded device state BEFORE replacing with loading spinner
    // Only capture from DOM if we have an existing state (i.e., refreshing within open modal)
    // If expandedDeviceState is null, we intentionally reset it (modal was closed/reopened)
    if (expandedDeviceState !== null) {
        const expandedItem = container.querySelector('.accordion-collapse.show');
        if (expandedItem) {
            const match = expandedItem.id.match(/^device-(.+)$/);
            if (match) {
                expandedDeviceState = match[1];
            }
        } else if (container.querySelector('.accordion')) {
            // Accordion exists but nothing is expanded - clear stale state
            expandedDeviceState = null;
        }
    }

    try {
        // Fetch both cards and devices in parallel
        const [cardsResponse, devicesResponse] = await Promise.all([
            fetch('./api/cards'),
            fetch('./api/devices')
        ]);

        if (!cardsResponse.ok) {
            throw new Error(t('cards.load_failed'));
        }
        if (!devicesResponse.ok) {
            throw new Error(t('cards.devices_failed'));
        }

        const cardsData = await cardsResponse.json();
        const devicesData = await devicesResponse.json();

        soundCards = cardsData.cards || [];
        soundCardDevices = devicesData.devices || [];

        renderSoundCards();
    } catch (error) {
        console.error('Error loading sound cards:', error);
        container.innerHTML = `
            <div class="alert alert-danger">
                <i class="fas fa-exclamation-triangle me-2"></i>
                ${th('cards.load_failed_because', { error: error.message })}
            </div>
        `;
    }
}

// Render sound cards list as accordion
function renderSoundCards() {
    const container = document.getElementById('soundCardsContainer');

    if (soundCards.length === 0) {
        container.innerHTML = `
            <div class="text-center py-4 text-muted">
                <i class="fas fa-sd-card fa-3x mb-3 opacity-50"></i>
                <p class="mb-0">${th('cards.none')}</p>
            </div>
        `;
        return;
    }

    // Determine which device should be expanded
    // Only auto-expand if exactly 1 device AND no saved state
    const shouldAutoExpand = soundCards.length === 1 && !expandedDeviceState;

    // Match a card to its device by name pattern:
    // For ALSA cards: alsa_card.pci-0000_00_1f.3 -> alsa_output.pci-0000_00_1f.3.analog-stereo
    // For Bluetooth: bluez_card.00_1A_7D_DA_71_13 -> bluez_sink.00_1A_7D_DA_71_13.a2dp_sink
    const findCardDevice = (card) => {
        const cardBase = card.name.replace('alsa_card.', '').replace('bluez_card.', '');
        return soundCardDevices.find(d => d.id && d.id.includes(cardBase));
    };

    // Two identical cards share a description, so fall back to the card number. device.cardIndex
    // is the ALSA card number and card.index the PulseAudio one; numbering them from both at once
    // can hand two cards the same "(card N)", so use ALSA only when every card has one. An
    // off-profile card matches a placeholder device that carries no cardIndex.
    const useAlsaCardNumbers = soundCards.every(c => findCardDevice(c)?.cardIndex != null);
    const cardLabel = makeCardDisambiguator(
        soundCards,
        c => c.description || c.name,
        c => useAlsaCardNumbers ? findCardDevice(c).cardIndex : c.index
    );

    const accordionHtml = soundCards.map((card, index) => {
        const cardKey = card.index.toString();
        const isExpanded = expandedDeviceState === cardKey || (shouldAutoExpand && index === 0);

        const availableProfiles = card.profiles.filter(p => p.isAvailable);
        const hasMultipleProfiles = availableProfiles.length > 1;

        const profileOptions = availableProfiles.map(profile => {
            const isActive = profile.name === card.activeProfile;
            let label = profile.description || profile.name;
            if (profile.sinks > 0 || profile.sources > 0) {
                const parts = [];
                if (profile.sinks > 0) parts.push(t('cards.outputs', { count: profile.sinks }));
                if (profile.sources > 0) parts.push(t('cards.inputs', { count: profile.sources }));
                label += ` (${parts.join(', ')})`;
            }
            return `<option value="${escapeHtml(profile.name)}" ${isActive ? 'selected' : ''}>${escapeHtml(label)}</option>`;
        }).join('');

        const activeProfile = availableProfiles.find(p => p.name === card.activeProfile);
        const activeDesc = activeProfile?.description || card.activeProfile;

        const muteState = getCardMuteDisplayState(card);
        const bootPreference = typeof card.bootMuted === 'boolean'
            ? (card.bootMuted ? 'muted' : 'unmuted')
            : 'unset';

        const busType = getCardBusType(card.name, card.activeProfile);
        const busIcon = getBusTypeIcon(busType);
        const busLabel = getBusTypeLabel(busType);

        const device = findCardDevice(card);
        const deviceAlias = device?.alias || '';
        const deviceId = device?.id || '';
        const deviceName = cardLabel(card);
        const maxVolumeDisplay = card.maxVolume !== null && card.maxVolume !== undefined ? card.maxVolume : 100;
        const isHidden = device?.hidden || false;

        return `
            <div class="accordion-item ${isHidden ? 'device-hidden' : ''}" id="device-item-${card.index}">
                <h2 class="accordion-header device-accordion-header">
                    ${isHidden ? '<div class="device-hidden-overlay"></div>' : ''}
                    <button class="accordion-button ${isExpanded ? '' : 'collapsed'}" type="button"
                            onclick="handleDeviceAccordionClick(event, 'device-${cardKey}')"
                            onkeydown="handleDeviceAccordionKeydown(event)">
                        <div class="device-header-content">
                            <span class="device-header-info">
                                <i class="${busIcon} text-primary me-2" title="${busLabel}"></i>
                                <span class="fw-bold device-header-name" title="${escapeHtml(deviceName)}">${escapeHtml(deviceName)}</span>
                                <label class="device-header-label">${th('cards.alias')}
                                <input type="text" class="device-header-alias form-control form-control-sm" aria-label="${th('cards.alias_for', { name: deviceName })}"
                                       value="${escapeHtml(deviceAlias)}"
                                       data-device-id="${escapeHtml(deviceId)}"
                                       ${deviceId ? '' : `disabled title="${th('cards.no_device')}"`}
                                       onchange="return saveDeviceAlias(this)"
                                       onkeydown="handleAliasKeydown(event, this)">
                                </label>
                            </span>
                            <div class="device-header-profile">
                                <span class="badge bg-secondary text-truncate" id="device-profile-badge-${card.index}">${escapeHtml(activeDesc)}</span>
                            </div>
                        </div>
                    </button>
                    <span class="device-header-volume small text-muted">${th('cards.max_volume_short', { percent: maxVolumeDisplay })}</span>
                    <button type="button" class="device-header-mute"
                          title="${escapeHtml(muteState.label)}"
                          aria-label="${escapeAttr(muteState.labelFor(deviceName))}"
                          data-label="${escapeAttr(deviceName)}"
                          data-card-name="${escapeJsString(card.name)}"
                          data-card-index="${card.index}"
                          onclick="handleDeviceHeaderMute(event, this)">
                        <i class="fas ${muteState.icon} ${muteState.iconClass}"></i>
                    </button>
                </h2>
                <div id="device-${cardKey}" class="accordion-collapse collapse ${isExpanded ? 'show' : ''}"
                     data-bs-parent="#soundCardsAccordion">
                    <div class="accordion-body">
                        <!-- Row 1: Max Volume slider with driver info -->
                        <div class="mb-2">
                            <label class="form-label small text-muted mb-1" for="settings-max-volume-${card.index}">${th('cards.max_volume')}</label>
                            <div class="d-flex align-items-center gap-2">
                                <input type="range" class="form-range flex-grow-1" min="0" max="100" step="1"
                                       value="${card.maxVolume || 100}"
                                       id="settings-max-volume-${card.index}"
                                       oninput="document.getElementById('settings-max-volume-value-${card.index}').textContent = this.value + '%'; updateDeviceHeaderVolume(${card.index}, this.value)"
                                       onchange="setDeviceMaxVolume('${escapeJsString(card.name)}', this.value, ${card.index})">
                                <span class="text-muted small volume-value-display" id="settings-max-volume-value-${card.index}">${card.maxVolume || 100}%</span>
                            </div>
                        </div>

                        <!-- Row 2: Boot Mute | Audio Profile -->
                        <div class="d-flex flex-wrap align-items-center gap-3 mb-1">
                            <div class="d-flex align-items-center gap-2">
                                <label class="form-label small text-muted mb-0" for="settings-boot-mute-select-${card.index}">${th('cards.boot_mute')}</label>
                                <select class="form-select form-select-sm" style="width: auto;"
                                        id="settings-boot-mute-select-${card.index}"
                                        onchange="setSoundCardBootMute('${escapeJsString(card.name)}', this.value, ${card.index})">
                                    <option value="unset" ${bootPreference === 'unset' ? 'selected' : ''}>${th('cards.boot_unset')}</option>
                                    <option value="muted" ${bootPreference === 'muted' ? 'selected' : ''}>${th('cards.boot_muted')}</option>
                                    <option value="unmuted" ${bootPreference === 'unmuted' ? 'selected' : ''}>${th('cards.boot_unmuted')}</option>
                                </select>
                            </div>
                            ${hasMultipleProfiles ? `
                                <div class="d-flex align-items-center gap-2 flex-grow-1">
                                    <label class="form-label small text-muted mb-0" for="settings-profile-select-${card.index}">${th('cards.profile')}</label>
                                    <select class="form-select form-select-sm flex-grow-1"
                                            id="settings-profile-select-${card.index}"
                                            onchange="setSoundCardProfile('${escapeJsString(card.name)}', this.value, ${card.index})">
                                        ${profileOptions}
                                    </select>
                                </div>
                            ` : `
                                <span class="text-muted small">
                                    <i class="fas fa-check-circle text-success me-1"></i>
                                    ${th('cards.profile_is', { name: activeDesc })}
                                </span>
                            `}
                        </div>
                        <div id="settings-card-message-${card.index}" class="small" style="min-height: 0;"></div>

                        <!-- Checkboxes -->
                        <div class="form-check mb-1">
                            <input class="form-check-input" type="checkbox"
                                   id="settings-device-hidden-${card.index}"
                                   ${device?.hidden ? 'checked' : ''}
                                   ${deviceId ? '' : 'disabled'}
                                   onchange="toggleDeviceHidden('${escapeJsString(deviceId)}', this.checked, ${card.index})">
                            <label class="form-check-label small" for="settings-device-hidden-${card.index}">
                                ${th('cards.hide')}
                            </label>
                        </div>

                        <div class="form-check mb-2" id="settings-hid-buttons-container-${card.index}">
                            <input class="form-check-input" type="checkbox"
                                   id="settings-hid-buttons-${card.index}"
                                   disabled
                                   onchange="toggleHidButtons('${escapeJsString(deviceId)}', this.checked, ${card.index})">
                            <label class="form-check-label small" for="settings-hid-buttons-${card.index}">
                                ${th('cards.hid_buttons')}
                            </label>
                            <span id="settings-hid-buttons-status-${card.index}" class="text-muted small ms-1"></span>
                        </div>

                        ${device?.capabilities ? `
                            <hr class="my-2" style="border-style: dotted; opacity: 0.3;">
                            <div class="small text-muted">
                                <span style="font-weight: 500;">${th('cards.capabilities')}</span>
                                ${device.capabilities.supportedSampleRates?.length > 0
                                    ? device.capabilities.supportedSampleRates.map(r => formatSampleRate(r)).join(' • ')
                                    : '?'}
                                &nbsp;|&nbsp;
                                ${device.capabilities.supportedBitDepths?.length > 0
                                    ? device.capabilities.supportedBitDepths.map(b => b + '-bit').join(' • ')
                                    : '?'}
                                &nbsp;|&nbsp;
                                ${device.capabilities.maxChannels
                                    ? th('setup.channel_count', { count: device.capabilities.maxChannels })
                                    : '?'}
                                ${device.capabilitySource === 'PulseAudioMax' ? ' <span class="badge bg-secondary" style="font-size: 0.65em;">' + th('cards.inferred') + '</span>' : ''}
                            </div>
                        ` : ''}
                        <div class="small text-muted mt-2" style="opacity: 0.7;">
                            <div style="font-weight: 500; margin-bottom: 0.25rem;">${th('cards.info')}</div>
                            ${card.driver ? `<div><span class="device-info-label">${th('cards.info_driver')}</span> ${escapeHtml(card.driver)}</div>` : ''}
                            ${device?.identifiers?.bluetoothMac ? `<div><span class="device-info-label">${th('cards.info_mac')}</span> ${escapeHtml(device.identifiers.bluetoothMac)}</div>` : ''}
                            ${device?.identifiers?.bluetoothCodec ? `<div><span class="device-info-label">${th('cards.info_codec')}</span> ${escapeHtml(device.identifiers.bluetoothCodec).toUpperCase()}</div>` : ''}
                            ${device?.identifiers?.busPath ? `<div><span class="device-info-label">${th('cards.info_bus')}</span> ${escapeHtml(device.identifiers.busPath)}</div>` : ''}
                            ${deviceId ? `<div><span class="device-info-label">${th('cards.info_output')}</span> ${escapeHtml(deviceId)}</div>` : ''}
                        </div>
                    </div>
                </div>
            </div>
        `;
    }).join('');

    container.innerHTML = `<div class="accordion" id="soundCardsAccordion">${accordionHtml}</div>`;

    // Add event listeners to sync button state with Bootstrap collapse events
    container.querySelectorAll('.accordion-collapse').forEach(collapse => {
        collapse.addEventListener('show.bs.collapse', () => {
            const button = collapse.closest('.accordion-item')?.querySelector('.accordion-button');
            if (button) button.classList.remove('collapsed');
        });
        collapse.addEventListener('hide.bs.collapse', () => {
            const button = collapse.closest('.accordion-item')?.querySelector('.accordion-button');
            if (button) button.classList.add('collapsed');
        });
    });

    // Update expandedDeviceState to match current DOM state if we auto-expanded
    if (shouldAutoExpand) {
        expandedDeviceState = soundCards[0].index.toString();
    }

    // Check HID button availability for each card
    soundCards.forEach(card => {
        const cardBase = card.name.replace('alsa_card.', '').replace('bluez_card.', '');
        const device = soundCardDevices.find(d => d.id && d.id.includes(cardBase));
        const hidContainer = document.getElementById(`settings-hid-buttons-container-${card.index}`);

        if (device?.id) {
            checkHidButtonStatus(device.id, card.index);
        } else {
            // No matching device found (e.g., card profile is "off") - hide HID option
            if (hidContainer) {
                hidContainer.style.display = 'none';
            }
        }
    });
}

// Handle mute button click in device accordion header
// Prevents accordion toggle and calls the mute function
function handleDeviceHeaderMute(event, button) {
    // Stop all event propagation to prevent accordion toggle
    event.stopPropagation();
    event.stopImmediatePropagation();
    event.preventDefault();

    // Prevent rapid clicks while API call is in flight (span doesn't support disabled)
    if (button.dataset.busy === 'true') {
        return false;
    }

    const cardName = button.dataset.cardName;
    const cardIndex = parseInt(button.dataset.cardIndex, 10);

    toggleSoundCardMute(cardName, cardIndex);

    return false;
}

// Update the max volume display in the device accordion header
function updateDeviceHeaderVolume(cardIndex, value) {
    const volumeSpan = document.querySelector(`#device-item-${cardIndex} .device-header-volume`);
    if (volumeSpan) {
        volumeSpan.textContent = t('cards.max_volume_short', { percent: value });
    }
}

function getCardMuteDisplayState(card) {
    if (typeof card.isMuted !== 'boolean') {
        return {
            isMuted: false,
            label: t('cards.mute_unknown'),
            labelFor: name => t('common.mute_name', { name }),
            icon: 'fa-question-circle',
            iconClass: 'text-muted'
        };
    }

    const isMuted = card.isMuted;
    return {
        isMuted,
        label: isMuted ? t('common.unmute') : t('common.mute'),
        labelFor: name => t(isMuted ? 'common.unmute_name' : 'common.mute_name', { name }),
        icon: isMuted ? 'fa-volume-mute' : 'fa-volume-up',
        iconClass: isMuted ? 'text-danger' : 'text-success'
    };
}

async function setSoundCardMute(cardName, muted, cardIndex) {
    // Find the mute button in the accordion header
    const button = document.querySelector(`#device-item-${cardIndex} .device-header-mute`);

    // Use data-busy attribute since span doesn't support disabled
    if (button) button.dataset.busy = 'true';

    try {
        const response = await fetch(`./api/cards/${encodeURIComponent(cardName)}/mute`, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ muted })
        });

        const result = await response.json();
        if (!response.ok) {
            throw new Error(serverText(result.message) || t('cards.mute_failed'));
        }

        const card = soundCards.find(c => c.name === cardName);
        if (card) {
            card.isMuted = muted;
            card.bootMuteMatchesCurrent = typeof card.bootMuted === 'boolean' && card.bootMuted === muted;
        }

        const muteState = getCardMuteDisplayState(card || { isMuted: muted, bootMuted: null, bootMuteMatchesCurrent: false });
        if (button) {
            const icon = button.querySelector('i');
            if (icon) {
                icon.className = `fas ${muteState.icon} ${muteState.iconClass}`;
            }
            button.setAttribute('aria-label', muteState.labelFor(button.dataset.label));
            button.setAttribute('title', muteState.label);
        }
    } catch (error) {
        console.error('Failed to set card mute:', error);
        showAlert(error.message, 'danger');
    } finally {
        if (button) delete button.dataset.busy;
    }
}

function toggleSoundCardMute(cardName, cardIndex) {
    const card = soundCards.find(c => c.name === cardName);
    const isMuted = typeof card?.isMuted === 'boolean' ? card.isMuted : false;
    return setSoundCardMute(cardName, !isMuted, cardIndex);
}

async function setSoundCardBootMute(cardName, value, cardIndex) {
    const select = document.getElementById(`settings-boot-mute-select-${cardIndex}`);
    if (!select || value === 'unset') {
        return;
    }

    select.disabled = true;

    try {
        const muted = value === 'muted';
        const response = await fetch(`./api/cards/${encodeURIComponent(cardName)}/boot-mute`, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ muted })
        });

        const result = await response.json();
        if (!response.ok) {
            throw new Error(serverText(result.message) || t('cards.boot_mute_failed'));
        }

        const card = soundCards.find(c => c.name === cardName);
        if (card) {
            card.bootMuted = muted;
            card.bootMuteMatchesCurrent = typeof card.isMuted === 'boolean' && card.isMuted === muted;
        }
        // Note: Boot mute doesn't affect the header mute button - it only shows current state
    } catch (error) {
        console.error('Failed to set boot mute:', error);
        showAlert(error.message, 'danger');
        const card = soundCards.find(c => c.name === cardName);
        if (card && select) {
            const fallback = typeof card.bootMuted === 'boolean'
                ? (card.bootMuted ? 'muted' : 'unmuted')
                : 'unset';
            select.value = fallback;
        }
    } finally {
        if (select) select.disabled = false;
    }
}

async function setDeviceMaxVolume(cardName, maxVolume, cardIndex) {
    const slider = document.getElementById(`settings-max-volume-${cardIndex}`);
    if (slider) slider.disabled = true;

    try {
        const volumeValue = parseInt(maxVolume);
        const response = await fetch(`./api/cards/${encodeURIComponent(cardName)}/max-volume`, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ maxVolume: volumeValue })
        });

        const result = await response.json();
        if (!response.ok) {
            throw new Error(serverText(result.message) || t('cards.max_volume_failed'));
        }

        const card = soundCards.find(c => c.name === cardName);
        if (card) {
            card.maxVolume = volumeValue;
        }

        showAlert(t('cards.max_volume_set', { percent: volumeValue }), 'success', 2000);
    } catch (error) {
        console.error('Failed to set max volume:', error);
        showAlert(error.message, 'danger');
        // Revert slider to previous value
        const card = soundCards.find(c => c.name === cardName);
        if (slider && card) {
            slider.value = card.maxVolume || 100;
            const valueDisplay = document.getElementById(`settings-max-volume-value-${cardIndex}`);
            if (valueDisplay) {
                valueDisplay.textContent = (card.maxVolume || 100) + '%';
            }
        }
    } finally {
        if (slider) slider.disabled = false;
    }
}

// Toggle device hidden state (affects both player and sink creation)
async function toggleDeviceHidden(deviceId, hidden, cardIndex) {
    const checkbox = document.getElementById(`settings-device-hidden-${cardIndex}`);
    if (!checkbox || !deviceId) return;

    checkbox.disabled = true;

    try {
        const response = await fetch(`./api/devices/${encodeURIComponent(deviceId)}/hidden`, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ hidden })
        });

        const result = await response.json();
        if (!response.ok) {
            throw new Error(serverText(result.message) || t('cards.hidden_failed'));
        }

        // Update local device state
        const device = soundCardDevices.find(d => d.id === deviceId);
        if (device) {
            device.hidden = hidden;
        }

        // Update visual treatment for hidden state
        const accordionItem = document.getElementById(`device-item-${cardIndex}`);
        const accordionHeader = accordionItem?.querySelector('.accordion-header');
        if (accordionItem && accordionHeader) {
            if (hidden) {
                // Add hidden styling
                accordionItem.classList.add('device-hidden');
                if (!accordionHeader.querySelector('.device-hidden-overlay')) {
                    const overlay = document.createElement('div');
                    overlay.className = 'device-hidden-overlay';
                    accordionHeader.insertBefore(overlay, accordionHeader.firstChild);
                }
            } else {
                // Remove hidden styling
                accordionItem.classList.remove('device-hidden');
                const overlay = accordionHeader.querySelector('.device-hidden-overlay');
                if (overlay) overlay.remove();
            }
        }

        // Refresh global devices array so sink/player creation modals reflect the change
        await refreshDevices();

        showAlert(hidden ? t('cards.now_hidden') : t('cards.now_visible'), 'success', 2000);
    } catch (error) {
        console.error('Failed to set hidden state:', error);
        showAlert(error.message, 'danger');
        // Revert checkbox on error
        checkbox.checked = !hidden;
    } finally {
        checkbox.disabled = false;
    }
}

// Check HID button status for a device
async function checkHidButtonStatus(deviceId, cardIndex) {
    const checkbox = document.getElementById(`settings-hid-buttons-${cardIndex}`);
    const statusSpan = document.getElementById(`settings-hid-buttons-status-${cardIndex}`);
    const container = document.getElementById(`settings-hid-buttons-container-${cardIndex}`);

    if (!deviceId || !checkbox) {
        if (container) container.style.display = 'none';
        return;
    }

    try {
        const response = await fetch(`./api/devices/${encodeURIComponent(deviceId)}/hid-status`);
        if (!response.ok) {
            if (container) container.style.display = 'none';
            return;
        }

        const status = await response.json();

        if (!status.hidButtonsAvailable) {
            // No HID buttons available - hide the option
            if (container) container.style.display = 'none';
            return;
        }

        // HID buttons are available
        if (container) container.style.display = '';
        checkbox.disabled = false;
        checkbox.checked = status.hidButtonsEnabled;

        if (statusSpan) {
            if (status.hidButtonsEnabled && status.inputDevicePath) {
                statusSpan.textContent = t('cards.hid_active');
                statusSpan.className = 'text-success small ms-1';
            } else {
                statusSpan.textContent = '';
            }
        }
    } catch (error) {
        console.error('Failed to check HID button status:', error);
        if (container) container.style.display = 'none';
    }
}

// Toggle HID button support for a device
async function toggleHidButtons(deviceId, enabled, cardIndex) {
    const checkbox = document.getElementById(`settings-hid-buttons-${cardIndex}`);
    const statusSpan = document.getElementById(`settings-hid-buttons-status-${cardIndex}`);

    if (!checkbox || !deviceId) return;

    checkbox.disabled = true;
    if (statusSpan) {
        statusSpan.textContent = t('cards.hid_switching');
        statusSpan.className = 'text-muted small ms-1';
    }

    try {
        const response = await fetch(`./api/devices/${encodeURIComponent(deviceId)}/hid-buttons`, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ enabled })
        });

        const result = await response.json();

        if (!response.ok) {
            throw new Error(serverText(result.message) || t('cards.hid_failed'));
        }

        checkbox.checked = result.hidButtonsEnabled;

        if (statusSpan) {
            if (result.hidButtonsEnabled) {
                statusSpan.textContent = t('cards.hid_active');
                statusSpan.className = 'text-success small ms-1';
            } else {
                statusSpan.textContent = '';
            }
        }

        showAlert(serverText(result.message), result.success ? 'success' : 'warning', 3000);
    } catch (error) {
        console.error('Failed to toggle HID buttons:', error);
        showAlert(error.message, 'danger');
        // Revert checkbox on error
        checkbox.checked = !enabled;
        if (statusSpan) statusSpan.textContent = '';
    } finally {
        checkbox.disabled = false;
    }
}

// Set a sound card's profile
async function setSoundCardProfile(cardName, profileName, cardIndex) {
    const select = document.getElementById(`settings-profile-select-${cardIndex}`);
    const statusBadge = document.getElementById(`device-profile-badge-${cardIndex}`);
    const messageDiv = document.getElementById(`settings-card-message-${cardIndex}`);

    if (select) select.disabled = true;
    if (messageDiv) {
        messageDiv.innerHTML = '<i class="fas fa-spinner fa-spin me-1"></i>' + th('cards.profile_changing') + '';
        messageDiv.className = 'small text-muted';
    }

    try {
        const response = await fetch(`./api/cards/${encodeURIComponent(cardName)}/profile`, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ profile: profileName })
        });

        const result = await response.json();

        if (!response.ok) {
            throw new Error(serverText(result.message) || t('cards.profile_failed'));
        }

        // Update local state
        const card = soundCards.find(c => c.name === cardName);
        if (card) {
            card.activeProfile = profileName;
            const profile = card.profiles.find(p => p.name === profileName);
            if (statusBadge && profile) {
                statusBadge.textContent = profile.description || profileName;
            }
        }

        if (messageDiv) {
            messageDiv.innerHTML = '<i class="fas fa-check text-success me-1"></i>' + th('cards.profile_changed') + '';
            messageDiv.className = 'small text-success';
            setTimeout(() => { messageDiv.innerHTML = ''; }, 3000);
        }

        // Refresh devices since profile change may affect available outputs
        await refreshDevices();

    } catch (error) {
        console.error('Failed to set card profile:', error);
        if (messageDiv) {
            messageDiv.innerHTML = `<i class="fas fa-exclamation-triangle me-1"></i>${escapeHtml(serverText(error.message))}`;
            messageDiv.className = 'small text-danger';
        }
        // Revert select to previous value
        const card = soundCards.find(c => c.name === cardName);
        if (select && card) {
            select.value = card.activeProfile;
        }
    } finally {
        if (select) select.disabled = false;
    }
}

// ============================================
// LOGS VIEWER
// ============================================

let logsData = [];
let logsSkip = 0;
const logsPageSize = 100;
let logsConnection = null;
let logsAutoScroll = true;
let logsLiveStream = true;
let logSearchTimeout = null;

// Each page has an address (#relays) and a part of the document (relaysView).
const PAGES = {
    players: {},
    setup: { open: () => openSetup(), close: () => clearInterval(setupTimer) },
    zones: { open: refreshSinks },
    relays: {
        open() {
            // What the last visit left may have been changed elsewhere.
            triggersData = null;
            document.getElementById('triggersEnabled').disabled = true;
            document.getElementById('triggersContainer').innerHTML = `<div class="text-center py-4 text-muted">${th('relays.loading')}</div>`;
            triggersRefreshInterval = setInterval(refreshTriggersState, 2000);
            return loadTriggers();
        },
        close() {
            clearInterval(triggersRefreshInterval);
            triggersRefreshInterval = null;
        }
    },
    settings: { open: () => Promise.all([loadSoundCards(), loadSystemSettings()]) },
    logs: {
        open() {
            logsData = [];
            logsSkip = 0;
            setupLogsSignalR();
            return refreshLogs();
        },
        close() {
            logsConnection?.stop();
            logsConnection = null;
        }
    }
};
let currentPage = 'players';

function showPage(name) {
    PAGES[currentPage].close?.();
    currentPage = name;
    for (const page in PAGES) document.getElementById(`${page}View`).classList.toggle('d-none', page !== name);
    for (const link of document.querySelectorAll('.nav-page, .dropdown-item[href="#logs"]')) {
        if (link.hash === `#${name}`) link.setAttribute('aria-current', 'page');
        else link.removeAttribute('aria-current');
    }
    if ((location.hash || '#players') !== `#${name}`) location.hash = name;
    window.scrollTo(0, 0);
    return PAGES[name].open?.();
}

const pageOfAddress = () => Object.hasOwn(PAGES, location.hash.slice(1)) ? location.hash.slice(1) : 'players';
// The navigation consists of links, so the browser's back button works, too.
window.addEventListener('hashchange', () => {
    if (pageOfAddress() !== currentPage) showPage(pageOfAddress());
});

// The pages show nothing useful before the sound cards, zones and players are there.
async function showStartedProgram() {
    setStartupOverlayVisible(false);
    // Outputs first, because the players and zones show their names
    await refreshDevices();
    await Promise.all([showPage(pageOfAddress()), refreshStatus(true)]);
    if (typeof Wizard !== 'undefined' && await Wizard.shouldShow()) await Wizard.show();
}

function toggleTheme() {
    const root = document.documentElement;
    root.dataset.bsTheme = root.dataset.bsTheme === 'dark' ? 'light' : 'dark';
    setSetting('theme', root.dataset.bsTheme);
}

// Setup SignalR for log streaming
function setupLogsSignalR() {
    if (typeof signalR === 'undefined' || logsConnection) return;

    logsConnection = new signalR.HubConnectionBuilder()
        .withUrl('./hubs/logs')
        .withAutomaticReconnect()
        .build();

    logsConnection.on('LogEntry', (entry) => {
        if (!logsLiveStream) return;

        // Check filters
        const levelFilter = document.getElementById('logLevelFilter').value;
        const categoryFilter = document.getElementById('logCategoryFilter').value;
        const searchFilter = document.getElementById('logSearchInput').value.toLowerCase();

        if (levelFilter && entry.level.toLowerCase() !== levelFilter) return;
        if (categoryFilter && entry.category !== categoryFilter) return;
        if (searchFilter && !entry.message.toLowerCase().includes(searchFilter)) return;

        // Add to top of list (newest first)
        logsData.unshift(entry);
        // Limit array size to prevent memory leak (matches DOM limit of 500)
        if (logsData.length > 500) {
            logsData.pop();
        }
        prependLogEntry(entry);
        updateLogsCount();

        // Auto-scroll to top if enabled
        if (logsAutoScroll) {
            document.getElementById('logsContainer').scrollTop = 0;
        }
    });

    logsConnection.on('InitialLogs', (entries) => {
        // Initial logs are sent on connection, but we already load via API
        // This is just for quick population if needed
    });

    logsConnection.start().catch(err => {
        console.log('Logs SignalR connection failed:', err);
    });
}

// Debounced search
function debouncedLogSearch() {
    if (logSearchTimeout) {
        clearTimeout(logSearchTimeout);
    }
    logSearchTimeout = setTimeout(refreshLogs, 300);
}

// Refresh logs (reset and reload)
async function refreshLogs() {
    logsSkip = 0;
    logsData = [];

    const container = document.getElementById('logsContainer');
    container.innerHTML = `
        <div class="text-center py-5 text-muted">
            <i class="fas fa-spinner fa-spin fa-2x mb-3"></i>
            <p>${th('logs.loading')}</p>
        </div>
    `;

    await loadLogs();
}

// Load logs from API
async function loadLogs() {
    const level = document.getElementById('logLevelFilter').value;
    const category = document.getElementById('logCategoryFilter').value;
    const search = document.getElementById('logSearchInput').value;

    const params = new URLSearchParams({
        skip: logsSkip,
        take: logsPageSize,
        newestFirst: true
    });

    if (level) params.append('level', level);
    if (category) params.append('category', category);
    if (search) params.append('search', search);

    try {
        const response = await fetch(`./api/logs?${params}`);
        if (!response.ok) throw new Error('Failed to fetch logs');

        const data = await response.json();

        if (logsSkip === 0) {
            logsData = data.entries;
            renderLogs();
        } else {
            logsData = [...logsData, ...data.entries];
            appendLogEntries(data.entries);
        }

        // Show/hide load more button
        const loadMore = document.getElementById('logsLoadMore');
        if (logsData.length < data.totalCount) {
            loadMore.classList.remove('d-none');
        } else {
            loadMore.classList.add('d-none');
        }

        updateLogsCount(data.totalCount);

    } catch (error) {
        console.error('Error loading logs:', error);
        const container = document.getElementById('logsContainer');
        container.innerHTML = `
            <div class="text-center py-5 text-danger">
                <i class="fas fa-exclamation-triangle fa-2x mb-3"></i>
                <p>${th('logs.failed')}</p>
            </div>
        `;
    }
}

// Load more logs (pagination)
function loadMoreLogs() {
    logsSkip += logsPageSize;
    loadLogs();
}

// Render all logs
function renderLogs() {
    const container = document.getElementById('logsContainer');

    if (logsData.length === 0) {
        container.innerHTML = `
            <div class="text-center py-5 text-muted empty-state">
                <i class="fas fa-scroll fa-3x mb-3 opacity-50"></i>
                <h5>${th('logs.none_title')}</h5>
                <p>${th('logs.none_text')}</p>
            </div>
        `;
        return;
    }

    container.innerHTML = logsData.map(entry => createLogEntryHtml(entry)).join('');
}

// Create HTML for a single log entry
function createLogEntryHtml(entry, isNew = false) {
    const time = new Date(entry.timestamp).toLocaleTimeString(language, {
        hour12: false,
        hour: '2-digit',
        minute: '2-digit',
        second: '2-digit'
    });

    const levelClass = entry.level.toLowerCase();

    return `
        <div class="log-entry${isNew ? ' new' : ''}">
            <span class="log-timestamp">${escapeHtml(time)}</span>
            <span class="log-level ${levelClass}">${escapeHtml(entry.level)}</span>
            <span class="log-category">${escapeHtml(entry.category)}</span>
            <div class="log-message">
                ${escapeHtml(entry.message)}
                ${entry.exception ? `<div class="log-exception">${escapeHtml(entry.exception)}</div>` : ''}
            </div>
        </div>
    `;
}

// Prepend a single log entry (for live streaming)
function prependLogEntry(entry) {
    const container = document.getElementById('logsContainer');
    const emptyState = container.querySelector('.empty-state');
    if (emptyState) {
        container.innerHTML = '';
    }

    const html = createLogEntryHtml(entry, true);
    container.insertAdjacentHTML('afterbegin', html);

    // Limit displayed entries for performance
    const entries = container.querySelectorAll('.log-entry');
    if (entries.length > 500) {
        entries[entries.length - 1].remove();
    }
}

// Append log entries (for pagination)
function appendLogEntries(entries) {
    const container = document.getElementById('logsContainer');
    const html = entries.map(e => createLogEntryHtml(e)).join('');
    container.insertAdjacentHTML('beforeend', html);
}

// Update the logs count badge
function updateLogsCount(total) {
    const countBadge = document.getElementById('logsCount');
    countBadge.textContent = (total !== undefined ? total : logsData.length).toLocaleString(language);
}

// Clear all logs
async function clearLogs() {
    if (!await showConfirm(t('logs.clear_title'), t('logs.clear_confirm'), t('logs.clear'), 'btn-danger')) return;

    try {
        const response = await fetch('./api/logs', { method: 'DELETE' });
        if (!response.ok) throw new Error(t('logs.clear_failed'));

        logsData = [];
        logsSkip = 0;
        renderLogs();
        updateLogsCount(0);
        showAlert(t('logs.cleared'), 'success');
    } catch (error) {
        showAlert(t('logs.clear_failed'), 'danger');
    }
}

// Download logs as text file
function downloadLogs() {
    // Build query string with current filters
    const level = document.getElementById('logLevelFilter').value;
    const category = document.getElementById('logCategoryFilter').value;
    const search = document.getElementById('logSearchInput').value;

    const params = new URLSearchParams();
    if (level) params.append('level', level);
    if (category) params.append('category', category);
    if (search) params.append('search', search);

    // Trigger download via browser (server handles file generation)
    window.location.href = `./api/logs/download?${params}`;
}

// Active diagnostics EventSource (for cancellation support)
let activeDiagnosticsEventSource = null;

// Download comprehensive diagnostics file with progress banner
function downloadDiagnostics() {
    const banner = document.getElementById('diagnostics-banner');
    const bannerText = document.getElementById('diagnostics-banner-text');
    const progressEl = document.getElementById('diagnostics-progress');

    if (!banner) {
        // Fallback to direct download if banner doesn't exist
        window.location.href = './api/diagnostics/download';
        return;
    }

    // Cancel any existing diagnostics generation
    if (activeDiagnosticsEventSource) {
        activeDiagnosticsEventSource.close();
        activeDiagnosticsEventSource = null;
    }

    // Show the banner
    banner.classList.remove('d-none');
    bannerText.textContent = t('diagnostics.running');
    progressEl.textContent = '';

    // Connect to SSE endpoint
    const eventSource = new EventSource('./api/diagnostics/stream');
    activeDiagnosticsEventSource = eventSource;

    eventSource.addEventListener('progress', (event) => {
        const data = JSON.parse(event.data);
        bannerText.textContent = t('diagnostics.phase', { phase: serverText(data.phase) });
        progressEl.textContent = `(${data.current}/${data.total})`;
    });

    eventSource.addEventListener('complete', (event) => {
        eventSource.close();
        activeDiagnosticsEventSource = null;

        // Decode base64 content to bytes (preserves UTF-8 encoding)
        const base64Content = event.data;
        const binaryString = atob(base64Content);
        const bytes = new Uint8Array(binaryString.length);
        for (let i = 0; i < binaryString.length; i++) {
            bytes[i] = binaryString.charCodeAt(i);
        }

        // Create blob and trigger download
        const blob = new Blob([bytes], { type: 'text/plain; charset=utf-8' });
        const url = URL.createObjectURL(blob);
        const filename = `multiroom-diagnostics-${new Date().toISOString().slice(0, 19).replace(/[T:]/g, '-')}.txt`;

        const a = document.createElement('a');
        a.href = url;
        a.download = filename;
        document.body.appendChild(a);
        a.click();
        document.body.removeChild(a);
        URL.revokeObjectURL(url);

        // Hide the banner
        banner.classList.add('d-none');
    });

    eventSource.addEventListener('error', (event) => {
        eventSource.close();
        activeDiagnosticsEventSource = null;
        bannerText.textContent = t('diagnostics.failed');
        progressEl.textContent = '';

        // Hide after 3 seconds
        setTimeout(() => {
            banner.classList.add('d-none');
        }, 3000);

        showAlert(t('diagnostics.failed'), 'danger');
    });

    // Also handle connection errors
    eventSource.onerror = () => {
        if (eventSource.readyState === EventSource.CLOSED) {
            return; // Already handled by 'error' event
        }
        eventSource.close();
        activeDiagnosticsEventSource = null;
        banner.classList.add('d-none');
        showAlert(t('diagnostics.lost'), 'danger');
    };
}

// Cancel diagnostics generation
function cancelDiagnostics() {
    const banner = document.getElementById('diagnostics-banner');

    if (activeDiagnosticsEventSource) {
        activeDiagnosticsEventSource.close();
        activeDiagnosticsEventSource = null;
    }

    if (banner) {
        banner.classList.add('d-none');
    }
}

// ============================================
// ONBOARDING WIZARD INTEGRATION
// ============================================

// Run the setup wizard manually
function runSetupWizard() {
    if (typeof OnboardingWizard !== 'undefined') {
        OnboardingWizard.start();
    } else {
        showAlert(t('wizard.unavailable'), 'warning');
    }
}

// Reset first-run state to allow wizard to show again
async function resetOnboarding() {
    if (!await showConfirm(t('wizard.reset_title'), t('wizard.reset_confirm'), t('wizard.reset'), 'btn-primary')) {
        return;
    }

    try {
        const response = await fetch('./api/onboarding/reset', {
            method: 'POST'
        });

        if (!response.ok) {
            throw new Error(t('wizard.reset_failed'));
        }

        showAlert(t('wizard.reset_done'), 'success');
    } catch (error) {
        console.error('Error resetting onboarding:', error);
        showAlert(error.message, 'danger');
    }
}

// Toggle handlers for switches
document.addEventListener('DOMContentLoaded', () => {
    const autoScrollSwitch = document.getElementById('logAutoScroll');
    const liveStreamSwitch = document.getElementById('logLiveStream');

    if (autoScrollSwitch) {
        autoScrollSwitch.addEventListener('change', (e) => {
            logsAutoScroll = e.target.checked;
        });
    }

    if (liveStreamSwitch) {
        liveStreamSwitch.addEventListener('change', (e) => {
            logsLiveStream = e.target.checked;
        });
    }
});

// ============================================
// RELAYS
// ============================================

let addBoardModal = null;
let triggersData = null;
let customSinksList = [];
let triggerSinksList = [];
let ftdiDevicesData = null;
let triggersRefreshInterval = null;
let triggersOperationCount = 0; // Counter to prevent refresh interval from clobbering state during overlapping operations


// Refresh only the trigger states (lightweight update without full reload)
async function refreshTriggersState() {
    // Skip refresh if an operation is in progress to prevent state clobbering
    if (triggersOperationCount > 0) {
        return;
    }
    if (!triggersData) return loadTriggers();
    try {
        const response = await fetch('./api/triggers');
        if (response.ok) {
            const newData = await response.json();
            // Recheck after await - an operation may have started while we were fetching
            if (triggersOperationCount > 0) {
                return;
            }
            if (JSON.stringify(newData.boards) !== JSON.stringify(triggersData?.boards)) {
                triggersData = newData;
                renderTriggers();
            }
        }
    } catch (error) {
        console.debug('Error refreshing triggers state:', error);
    }
}

// Load triggers status and custom sinks from API
async function loadTriggers() {
    const container = document.getElementById('triggersContainer');
    triggersOperationCount++;
    try {
        const [triggersResponse, sinksResponse, devicesResponse] = await Promise.all([
            fetch('./api/triggers'),
            fetch('./api/sinks'),
            fetch('./api/triggers/devices/all')
        ]);

        if (!triggersResponse.ok) throw new Error(t('relays.load_failed'));
        if (!sinksResponse.ok) throw new Error(t('zones.load_failed'));

        const loaded = await triggersResponse.json();
        const sinksData = await sinksResponse.json();
        customSinksList = sinksData.sinks || [];

        if (devicesResponse.ok) {
            // Store unified device data (includes both FTDI and HID)
            ftdiDevicesData = await devicesResponse.json();
            // All boards are supported. Serial ones are only searched for in the dialog for a new board.
            ftdiDevicesData.libraryAvailable = true;
        } else {
            ftdiDevicesData = { devices: [], count: 0, ftdiCount: 0, hidCount: 0 };
        }

        triggersData = loaded;
        renderTriggers();
    } catch (error) {
        console.error('Error loading triggers:', error);
        // The next refresh tries again.
        triggersData = null;
        document.getElementById('triggersEnabled').disabled = true;
        container.innerHTML = `
            <div class="alert alert-danger">
                <i class="fas fa-exclamation-triangle me-2"></i>
                ${th('relays.load_failed_because', { error: error.message })}
            </div>
        `;
    } finally {
        triggersOperationCount--;
    }
}

function renderTriggers() {
    const container = document.getElementById('triggersContainer');
    const enabledCheckbox = document.getElementById('triggersEnabled');
    const errorDiv = document.getElementById('triggersError');

    if (!triggersData) {
        container.innerHTML = '<div class="text-center py-4 text-muted">' + th('relays.no_data') + '</div>';
        return;
    }

    const noHardware = ftdiDevicesData && !ftdiDevicesData.libraryAvailable && ftdiDevicesData.count === 0;
    enabledCheckbox.checked = triggersData.enabled;
    enabledCheckbox.disabled = noHardware;
    errorDiv.classList.toggle('d-none', !noHardware);
    document.getElementById('triggersErrorText').textContent = noHardware ? t('relays.no_hardware') : '';

    // Expose the current sink list to chip-picker handlers (and the wizard).
    triggerSinksList = customSinksList;

    if (triggersData.boards.length === 0) {
        container.innerHTML = `
            <div class="empty-state">
                <i class="fas fa-plug"></i>
                <p>${th('relays.none')}</p>
            </div>
        `;
        return;
    }

    const controlsDisabled = noHardware || !triggersData.enabled;
    const focused = document.activeElement?.id;
    container.innerHTML = `<p class="page-intro">${th('relays.switch_hint')}</p>` + triggersData.boards.map(board => renderBoard(board, controlsDisabled)).join('');
    if (focused) document.getElementById(focused)?.focus();
}

function renderBoard(board, controlsDisabled) {
    const boardId = escapeJsAttr(board.boardId);
    const boardIdSafe = board.boardId.replace(/[^a-zA-Z0-9]/g, '_');
    const name = board.displayName || board.boardId;
    const type = { Ftdi: 'FTDI', UsbHid: 'HID', Lcus: 'LCUS', Virtual: t('relays.type_virtual'), Gpio: t('relays.type_gpio') }[board.boardType] ?? board.boardType;
    const behavior = (setting, values) => `
        <label for="${setting}-${boardIdSafe}">${th(`relays.${setting}`)}</label>
        <select id="${setting}-${boardIdSafe}" class="form-select" onchange="updateBoardBehavior('${boardId}', '${setting}Behavior', this.value)">
            ${values.map(([value, text]) => `<option value="${value}" ${board[`${setting}Behavior`] === value ? 'selected' : ''}>${th(text)}</option>`).join('')}
        </select>`;
    const offOrOn = [['AllOff', 'relays.all_off'], ['AllOn', 'relays.all_on']];

    return `
        <section class="panel relay-board">
            <div class="panel-head">
                <h2 title="${escapeAttr(name)}">${escapeHtml(name)}</h2>
                <div class="dropdown">
                    <button type="button" class="icon-button" data-bs-toggle="dropdown" aria-expanded="false" aria-label="${th('common.more_actions', { name })}">
                        <i class="fas fa-ellipsis-vertical" aria-hidden="true"></i>
                    </button>
                    <ul class="dropdown-menu dropdown-menu-end">
                        <li><button type="button" class="dropdown-item" onclick="editBoard('${boardId}')">${th('common.edit')}</button></li>
                        <li><button type="button" class="dropdown-item" onclick="reconnectBoard('${boardId}')">${th('relays.reconnect')}</button></li>
                        <li><hr class="dropdown-divider"></li>
                        <li><button type="button" class="dropdown-item text-danger" onclick="removeBoard('${boardId}')">${th('common.remove')}</button></li>
                    </ul>
                </div>
            </div>
            <div class="${board.isConnected ? 'text-muted' : 'text-danger'}">
                ${th(board.isConnected ? 'relays.board_connected' : 'relays.board_disconnected', { type, count: board.channelCount })}
            </div>
            <div class="text-muted small">
                ${th('relays.id', { id: board.boardId })}${board.usbPath ? `, ${th('relays.port', { port: board.usbPath })}` : ''}
                ${board.isPortBased ? `<br><i class="fas fa-triangle-exclamation" aria-hidden="true"></i> ${th('relays.port_based_hint')}` : ''}
            </div>
            <div class="relay-behavior" title="${th('relays.behavior_hint')}">
                ${behavior('startup', offOrOn)}
                ${behavior('shutdown', [...offOrOn, ['NoChange', 'relays.no_change']])}
            </div>
            ${board.errorMessage ? `<div class="panel-note"><i class="fas fa-exclamation-triangle me-1" aria-hidden="true"></i>${escapeHtml(serverText(board.errorMessage))}</div>` : ''}
            ${board.gpio?.lines ? `<div class="small mb-2">${th(board.gpio.activeLow ? 'relays.gpio_note_low' : 'relays.gpio_note_high', { lines: board.gpio.lines.join(', ') })}</div>` : ''}
            ${board.boardType === 'Virtual' ? `<div class="small mb-2">${th('relays.virtual_note')}</div>` : ''}
            ${board.triggers.map(trigger => renderRelay(board, trigger, controlsDisabled)).join('')}
        </section>
    `;
}

function renderRelay(board, trigger, controlsDisabled) {
    const boardId = escapeJsAttr(board.boardId);
    const channel = trigger.channel;
    const id = `${board.boardId.replace(/[^a-zA-Z0-9]/g, '_')}-${channel}`;
    const name = t('relays.channel', { number: channel });
    const isOn = trigger.relayState === 'On';
    const disabled = controlsDisabled ? 'disabled' : '';
    const switchingDisabled = controlsDisabled || !board.isConnected ? 'disabled' : '';
    const switchTo = (on, text, label) => `
        <button type="button" class="btn btn-outline-secondary" id="relay-${on ? 'on' : 'off'}-${id}" aria-label="${th(label, { number: channel })}"
                onclick="testTrigger('${boardId}', ${channel}, ${on})" ${switchingDisabled}>${th(text)}</button>`;

    return `
        <div class="relay-row ${trigger.customSinkNames.length || trigger.isOverridden ? '' : 'is-unused'}" role="group" aria-label="${escapeAttr(name)}">
            <div class="relay-head">
                <strong>${escapeHtml(name)}</strong>
                <div class="relay-state ${isOn ? 'is-on' : ''}">${th(`relays.state.${trigger.relayState}`)}</div>
                <div class="relay-switch">
                    ${switchTo(true, 'relays.on', 'relays.turn_on')}
                    ${switchTo(false, 'relays.off', 'relays.turn_off')}
                </div>
            </div>
            <div id="trigger-sink-${id}" class="trigger-sink-picker">
                ${renderSinkChips(board.boardId, channel, trigger.customSinkNames, customSinksList, controlsDisabled)}
            </div>
            <label>${th('relays.on_delay')}
                <input type="number" class="form-control" id="trigger-on-delay-${id}" value="${trigger.onDelaySeconds ?? 0}"
                       min="0" max="3600" step="0.1" onchange="saveOnDelay('${boardId}', ${channel}, this)" ${disabled}>
            </label>
            <label>${th('relays.off_delay')}
                <input type="number" class="form-control" id="trigger-delay-${id}" value="${trigger.offDelaySeconds}"
                       min="0" max="3600" step="1" onchange="saveOffDelay('${boardId}', ${channel}, this)" ${disabled}>
            </label>
            <label class="relay-hold form-switch" title="${th('relays.override_hint')}">
                <input class="form-check-input" type="checkbox" role="switch" id="trigger-override-${id}" aria-label="${th('relays.override_label', { number: channel })}"
                       ${trigger.isOverridden ? 'checked' : ''} ${switchingDisabled} onchange="setChannelOverride('${boardId}', ${channel}, this.checked)">
                ${th('relays.override')}
            </label>
        </div>
    `;
}

// Toggle triggers enabled
async function toggleTriggersEnabled(enabled) {
    try {
        const response = await fetch('./api/triggers/enabled', {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ enabled })
        });

        if (!response.ok) {
            const error = await response.json();
            throw new Error(serverText(error.message) || t('relays.enable_failed'));
        }

        triggersData = await response.json();
        renderTriggers();
        showAlert(t(enabled ? 'relays.enabled' : 'relays.disabled'), 'success');
    } catch (error) {
        console.error('Error toggling triggers:', error);
        showAlert(t('relays.enable_failed_because', { error: error.message }), 'danger');
        document.getElementById('triggersEnabled').checked = !enabled;
    }
}

// Selects a channel count, also one that the list does not offer, such as an LCUS board with 3
function selectChannelCount(select, count) {
    select.querySelector('[data-odd]')?.remove();
    if (![...select.options].some(option => option.value === String(count))) {
        const option = document.createElement('option');
        option.value = option.textContent = String(count);
        option.dataset.odd = 'true';
        select.append(option);
    }
    select.value = String(count);
}

// Show add board dialog
async function showAddBoardDialog() {
    if (!addBoardModal) {
        addBoardModal = new bootstrap.Modal(document.getElementById('addBoardModal'));
    }

    // Populate device selector
    const select = document.getElementById('addBoardDeviceSelect');
    select.innerHTML = '<option value="">' + th('relays.devices_loading') + '</option>';

    try {
        const response = await fetch('./api/triggers/devices/all?search=true');
        const data = await response.json();
        ftdiDevicesData = data;

        // Filter out already-configured devices by boardId
        const configuredIds = triggersData?.boards?.map(b => b.boardId) || [];
        const availableDevices = data.devices.filter(d => !configuredIds.includes(d.boardId));

        if (availableDevices.length === 0) {
            select.innerHTML = '<option value="">' + th('relays.devices_none') + '</option>';
        } else {
            select.innerHTML = '<option value="">' + th('relays.choose_board') + '</option>' +
                availableDevices.map(d => {
                    // Use boardId as the value (consistent with RelayDeviceInfo)
                    const id = d.boardId;
                    // Build label showing type
                    const typeLabel = { UsbHid: 'HID', Modbus: 'Modbus', Lcus: 'LCUS' }[d.boardType] || 'FTDI';
                    // For FTDI boards, don't show channel count in label (user will select model)
                    const isFtdi = d.boardType === 'Ftdi';
                    const channelPart = !isFtdi && d.channelCount ? t('relays.option_channels', { count: d.channelCount }) : '';
                    const detectedNote = !isFtdi && d.channelCountDetected ? t('relays.option_detected') : '';
                    // Always show USB port for differentiation, plus serial if available
                    const usbPort = extractUsbPort(d.usbPath);
                    const portPart = usbPort || '';
                    const serialPart = d.serialNumber ? t('relays.option_serial', { number: d.serialNumber }) : '';
                    const idParts = [portPart, serialPart].filter(Boolean).join(', ');
                    const label = `[${typeLabel}] ${d.description || t('relays.board')}${channelPart}${detectedNote}${idParts ? ` (${idParts})` : ''}`;
                    return `<option value="${escapeHtml(id)}" data-port-based="${d.isPathBased}" data-board-type="${d.boardType}" data-channel-count="${d.channelCount}" data-channel-detected="${d.channelCountDetected}">${escapeHtml(label)}</option>`;
                }).join('');
        }
    } catch (error) {
        select.innerHTML = '<option value="">' + th('relays.load_failed') + '</option>';
    }

    const channelCountSelect = document.getElementById('addBoardChannelCount');
    const channelCountGroup = document.getElementById('addBoardChannelCountGroup');
    const ftdiModelGroup = document.getElementById('addBoardFtdiModelGroup');
    const ftdiModelSelect = document.getElementById('addBoardFtdiModel');

    // Update port warning visibility and channel count/model selector on selection change
    select.onchange = function() {
        const option = this.options[this.selectedIndex];
        const isPortBased = option?.dataset?.portBased === 'true';
        const channelDetected = option?.dataset?.channelDetected === 'true';
        const channelCount = option?.dataset?.channelCount;
        const boardType = option?.dataset?.boardType;
        const isFtdi = boardType === 'Ftdi';

        document.getElementById('addBoardPortWarning').classList.toggle('d-none', !isPortBased);

        // Show FTDI model selector for FTDI boards, channel count for others
        ftdiModelGroup.classList.toggle('d-none', !isFtdi);
        channelCountGroup.classList.toggle('d-none', isFtdi);

        if (isFtdi) {
            // For FTDI boards, default to 8-channel model
            ftdiModelSelect.value = 'Ro8';
        } else {
            // Auto-fill channel count from detected value for HID boards
            if (channelCount) {
                selectChannelCount(channelCountSelect, channelCount);
            }

            // Disable channel count selector if auto-detected
            channelCountSelect.disabled = channelDetected;
            if (channelDetected) {
                channelCountGroup.title = t('relays.count_detected');
            } else {
                channelCountGroup.title = '';
            }
        }
    };

    document.getElementById('addBoardDisplayName').value = '';
    selectChannelCount(channelCountSelect, 8);
    channelCountSelect.disabled = false;
    channelCountGroup.title = '';
    ftdiModelSelect.value = 'Ro8';
    ftdiModelGroup.classList.add('d-none');
    channelCountGroup.classList.remove('d-none');
    document.getElementById('addBoardPortWarning').classList.add('d-none');

    addBoardModal.show();
}

// The entry of the model lists that fits a saved FTDI board
function ftdiModel(board) {
    return `${board.pinsInOrder || ![4, 8].includes(board.channelCount) ? 'Generic' : 'Ro'}${board.channelCount}`;
}

// Add a new board
async function addBoard() {
    const select = document.getElementById('addBoardDeviceSelect');
    const boardId = select.value;
    const displayName = document.getElementById('addBoardDisplayName').value.trim();

    // Get board type from selected option
    const selectedOption = select.options[select.selectedIndex];
    const boardType = selectedOption?.dataset?.boardType || 'Unknown';
    const isFtdi = boardType === 'Ftdi';

    // Get channel count from appropriate selector based on board type
    let channelCount, pinsInOrder;
    if (isFtdi) {
        // For FTDI boards, get channel count from model selector
        const ftdiModelSelect = document.getElementById('addBoardFtdiModel');
        const selectedModel = ftdiModelSelect.options[ftdiModelSelect.selectedIndex];
        channelCount = parseInt(selectedModel.dataset.channels, 10);
        pinsInOrder = selectedModel.value.startsWith('Generic');
    } else {
        // For HID and other boards, use the channel count selector
        channelCount = parseInt(document.getElementById('addBoardChannelCount').value, 10);
    }

    if (!boardId) {
        showAlert(t('relays.select_device'), 'danger');
        return;
    }

    try {
        const response = await fetch('./api/triggers/boards', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ boardId, displayName: displayName || null, channelCount, pinsInOrder, boardType })
        });

        if (!response.ok) {
            const error = await response.json();
            throw new Error(serverText(error.message) || t('relays.add_failed'));
        }

        addBoardModal.hide();
        await loadTriggers();
        showAlert(t('relays.added'), 'success');
    } catch (error) {
        console.error('Error adding board:', error);
        showAlert(t('relays.add_failed_because', { error: error.message }), 'danger');
    }
}

let addGpioBoardModal = null;

function showAddGpioBoardDialog() {
    const modal = document.getElementById('addGpioBoardModal');
    addGpioBoardModal ??= new bootstrap.Modal(modal);
    modal.querySelector('form').reset();
    document.getElementById('gpioError').textContent = '';
    addGpioBoardModal.show();
}

async function addGpioBoard() {
    const error = document.getElementById('gpioError');
    const fields = document.getElementById('gpioLines').value.split(',').map(s => s.trim());
    const lines = fields.map(Number);
    if (fields.length > 16 || fields.some(s => !/^\d+$/.test(s) || Number(s) > 27)) {
        error.textContent = t('relays.gpio_invalid');
        return;
    }
    if (new Set(lines).size !== lines.length) {
        error.textContent = t('relays.gpio_duplicate');
        return;
    }
    const displayName = document.getElementById('gpioName').value.trim() || null;
    const activeLow = document.getElementById('gpioPolarity').value === 'low';
    try {
        const response = await fetch('./api/triggers/boards', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ boardType: 'Gpio', displayName, gpio: { lines, activeLow } })
        });
        const board = await response.json();
        if (!response.ok) throw new Error(serverText(board.message) || t('relays.gpio_add_failed'));
        addGpioBoardModal.hide();
        await loadTriggers();
        if (board.errorMessage) showAlert(serverText(board.errorMessage), 'warning');
        else showAlert(t('relays.gpio_added'), 'success');
    } catch (e) {
        error.textContent = serverText(e.message);
    }
}

// Show add virtual board dialog
let addVirtualBoardModal = null;

function showAddVirtualBoardDialog() {
    if (!addVirtualBoardModal) {
        addVirtualBoardModal = new bootstrap.Modal(document.getElementById('addVirtualBoardModal'));
    }
    document.getElementById('addVirtualBoardDisplayName').value = '';
    document.getElementById('addVirtualBoardChannelCount').value = '2';
    addVirtualBoardModal.show();
}

// Add a new virtual board
async function addVirtualBoard() {
    const displayName = document.getElementById('addVirtualBoardDisplayName').value.trim();
    const channelCount = parseInt(document.getElementById('addVirtualBoardChannelCount').value, 10);

    try {
        const response = await fetch('./api/triggers/boards', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ boardType: 'Virtual', displayName: displayName || null, channelCount })
        });

        if (!response.ok) {
            const error = await response.json();
            throw new Error(serverText(error.message) || t('relays.virtual_add_failed'));
        }

        addVirtualBoardModal.hide();
        await loadTriggers();
        showAlert(t('relays.virtual_added'), 'success');
    } catch (error) {
        console.error('Error adding virtual board:', error);
        showAlert(t('relays.virtual_add_failed_because', { error: error.message }), 'danger');
    }
}

// Remove a board
async function removeBoard(boardId) {
    const confirmed = await showConfirm(
        t('relays.remove_title'),
        t('relays.remove_confirm', { name: boardId }),
        t('common.remove'),
        'btn-danger'
    );

    if (!confirmed) {
        return;
    }

    // Prevent refresh interval from clobbering expanded state during this operation
    triggersOperationCount++;

    try {
        // Use query params for board IDs that contain slashes (e.g., LCUS:/dev/ttyUSB0)
        const url = boardId.includes('/')
            ? `./api/triggers/boards/remove?boardId=${encodeURIComponent(boardId)}`
            : `./api/triggers/boards/${encodeURIComponent(boardId)}`;
        const response = await fetch(url, {
            method: 'DELETE'
        });

        if (!response.ok) {
            const error = await response.json();
            throw new Error(serverText(error.message) || t('relays.remove_failed'));
        }

        await loadTriggers();
        showAlert(t('relays.removed'), 'success');
    } catch (error) {
        console.error('Error removing board:', error);
        showAlert(t('relays.remove_failed_because', { error: error.message }), 'danger');
    } finally {
        triggersOperationCount--;
    }
}

// Edit board settings (channel count, display name)
async function editBoard(boardId) {
    const board = triggersData?.boards?.find(b => b.boardId === boardId);
    if (!board) return;

    // Check board type
    const isFtdi = board.boardType === 'Ftdi';

    // Check if this device has auto-detected channel count (only relevant for non-FTDI)
    // Look up the device in the detected devices list
    let channelCountDetected = board.boardType === 'Gpio';
    if (!channelCountDetected && !isFtdi && ftdiDevicesData?.devices) {
        const device = ftdiDevicesData.devices.find(d => {
            // Match by board ID (could be serial-based or path-based)
            const deviceBoardId = d.boardId ||
                (d.serialNumber ? `HID:${d.serialNumber}` : null) ||
                (d.serialNumber ? d.serialNumber : null);
            return deviceBoardId === boardId ||
                   (d.serialNumber && boardId.includes(d.serialNumber));
        });
        if (device) {
            channelCountDetected = device.channelCountDetected === true;
        }
    }

    // Show combined edit modal
    const modal = document.getElementById('editBoardModal');
    const displayNameInput = document.getElementById('editBoardDisplayName');
    const channelCountSelect = document.getElementById('editBoardChannelCount');
    const channelCountGroup = document.getElementById('editBoardChannelCountGroup');
    const channelCountHelp = document.getElementById('editBoardChannelCountHelp');
    const ftdiModelGroup = document.getElementById('editBoardFtdiModelGroup');
    const ftdiModelSelect = document.getElementById('editBoardFtdiModel');
    const boardIdInput = document.getElementById('editBoardId');
    const boardTypeInput = document.getElementById('editBoardType');
    const saveBtn = document.getElementById('editBoardSaveBtn');

    // Populate form
    boardIdInput.value = boardId;
    boardTypeInput.value = board.boardType || '';
    displayNameInput.value = board.displayName || '';

    // Show appropriate selector based on board type
    if (isFtdi) {
        // For FTDI boards, show model selector
        ftdiModelGroup.classList.remove('d-none');
        channelCountGroup.classList.add('d-none');
        ftdiModelSelect.value = ftdiModel(board);
    } else {
        // For HID and other boards, show channel count selector
        ftdiModelGroup.classList.add('d-none');
        channelCountGroup.classList.toggle('d-none', board.boardType === 'Gpio');
        selectChannelCount(channelCountSelect, board.channelCount);
        // Disable channel count if auto-detected
        channelCountSelect.disabled = channelCountDetected;
        channelCountHelp.classList.toggle('d-none', !channelCountDetected);
    }

    const bsModal = new bootstrap.Modal(modal);

    // Clean up any previous handlers by cloning the button
    const newSaveBtn = saveBtn.cloneNode(true);
    saveBtn.parentNode.replaceChild(newSaveBtn, saveBtn);

    newSaveBtn.addEventListener('click', async () => {
        const newName = displayNameInput.value.trim();

        // Get channel count from appropriate selector based on board type
        let newCount, pinsInOrder;
        if (isFtdi) {
            const selectedModel = ftdiModelSelect.options[ftdiModelSelect.selectedIndex];
            newCount = parseInt(selectedModel.dataset.channels, 10);
            pinsInOrder = selectedModel.value.startsWith('Generic');
        } else {
            newCount = parseInt(channelCountSelect.value, 10);
        }

        try {
            // Use query params for board IDs that contain slashes (e.g., LCUS:/dev/ttyUSB0)
            const url = boardId.includes('/')
                ? `./api/triggers/boards/settings?boardId=${encodeURIComponent(boardId)}`
                : `./api/triggers/boards/${encodeURIComponent(boardId)}`;
            const response = await fetch(url, {
                method: 'PUT',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({
                    displayName: newName || null,
                    channelCount: channelCountDetected ? null : newCount,
                    pinsInOrder
                })
            });

            if (!response.ok) {
                const error = await response.json();
                throw new Error(serverText(error.message) || t('relays.board_failed'));
            }

            bsModal.hide();
            await loadTriggers();
            showAlert(t('relays.board_updated'), 'success');
        } catch (error) {
            console.error('Error updating board:', error);
            showAlert(t('relays.board_failed_because', { error: error.message }), 'danger');
        }
    });

    bsModal.show();

    // Focus display name input when modal is shown
    modal.addEventListener('shown.bs.modal', function focusHandler() {
        modal.removeEventListener('shown.bs.modal', focusHandler);
        displayNameInput.focus();
        displayNameInput.select();
    });
}

// Update board startup or shutdown behavior
async function updateBoardBehavior(boardId, behaviorType, value) {

    // Prevent refresh interval from clobbering expanded state during this operation
    triggersOperationCount++;

    try {
        // Use query params for board IDs that contain slashes (e.g., LCUS:/dev/ttyUSB0)
        const url = boardId.includes('/')
            ? `./api/triggers/boards/settings?boardId=${encodeURIComponent(boardId)}`
            : `./api/triggers/boards/${encodeURIComponent(boardId)}`;
        const response = await fetch(url, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ [behaviorType]: value })
        });

        if (!response.ok) {
            const errorText = await response.text();
            let errorMessage = t('relays.board_failed');
            if (errorText) {
                try {
                    const error = JSON.parse(errorText);
                    errorMessage = error.message || errorMessage;
                } catch {
                    errorMessage = errorText;
                }
            }
            throw new Error(serverText(errorMessage));
        }

        // Update local data
        const board = triggersData?.boards?.find(b => b.boardId === boardId);
        if (board) {
            board[behaviorType] = value;
        }

        showAlert(t('relays.board_updated'), 'success');
    } catch (error) {
        console.error(`Error updating ${behaviorType}:`, error);
        showAlert(t('relays.board_failed_because', { error: error.message }), 'danger');
        // Revert the dropdown by reloading
        await loadTriggers();
    } finally {
        triggersOperationCount--;
    }
}

// Reconnect a specific board
async function reconnectBoard(boardId) {
    // Prevent refresh interval from clobbering expanded state during this operation
    triggersOperationCount++;

    try {
        // Use query params for board IDs that contain slashes (e.g., LCUS:/dev/ttyUSB0)
        const url = boardId.includes('/')
            ? `./api/triggers/boards/reconnect?boardId=${encodeURIComponent(boardId)}`
            : `./api/triggers/boards/${encodeURIComponent(boardId)}/reconnect`;
        const response = await fetch(url, {
            method: 'POST'
        });

        const boardStatus = await response.json();
        await loadTriggers();

        if (boardStatus.isConnected) {
            showAlert(t('relays.reconnected', { name: boardId }), 'success');
        } else {
            showAlert(t('relays.reconnect_error', { error: serverText(boardStatus.errorMessage) || t('common.unknown_error') }), 'warning');
        }
    } catch (error) {
        console.error('Error reconnecting board:', error);
        showAlert(t('relays.reconnect_error', { error: error.message }), 'danger');
    } finally {
        triggersOperationCount--;
    }
}

// Look up the in-memory trigger object for a board/channel.
function getTrigger(boardId, channel) {
    const board = triggersData?.boards?.find(b => b.boardId === boardId);
    return board?.triggers?.find(trigger => trigger.channel === channel);
}

// Render the selected-sink chips plus an "add" dropdown for a channel.
function renderSinkChips(boardId, channel, names, allSinks, disabled) {
    const safeNames = names || [];
    const chips = safeNames.map(name => {
        const sink = (allSinks || []).find(s => s.name === name);
        const label = sink ? (sink.description || sink.name) : name;
        const remove = disabled ? '' :
            `<button type="button" aria-label="${th('relays.remove_zone', { name: label })}" title="${th('relays.remove_zone_hint')}"
                     onclick="removeTriggerSink('${escapeJsAttr(boardId)}', ${channel}, '${escapeJsAttr(name)}')"><i class="fas fa-xmark" aria-hidden="true"></i></button>`;
        return `<span class="chip">${escapeHtml(label)}${remove}</span>`;
    }).join('');

    const remaining = (allSinks || []).filter(s => !safeNames.includes(s.name));
    const addControl = (disabled || remaining.length === 0) ? '' : `
        <select class="form-select" aria-label="${th('relays.add_zone_to', { number: channel })}"
                onchange="addTriggerSink('${escapeJsAttr(boardId)}', ${channel}, this.value); this.value='';">
            <option value="">${th(safeNames.length ? 'relays.add_zone' : 'relays.choose_zone')}</option>
            ${remaining.map(s => `<option value="${escapeAttr(s.name)}">${escapeHtml(s.description || s.name)}</option>`).join('')}
        </select>`;

    const empty = safeNames.length || addControl ? '' : '<span class="text-muted">' + th('relays.unassigned') + '</span>';
    return `<div class="chips">${chips}${empty}${addControl}</div>`;
}

async function addTriggerSink(boardId, channel, sinkName) {
    if (!sinkName) return;
    const trigger = getTrigger(boardId, channel);
    if (!trigger) return;
    await saveTrigger(boardId, channel, { customSinkNames: [...new Set([...(trigger.customSinkNames || []), sinkName])] });
}

async function removeTriggerSink(boardId, channel, sinkName) {
    const trigger = getTrigger(boardId, channel);
    if (!trigger) return;
    await saveTrigger(boardId, channel, { customSinkNames: (trigger.customSinkNames || []).filter(n => n !== sinkName) });
}

// Preserve references so the onboarding wizard can restore these after overriding.
const appAddTriggerSink = addTriggerSink;
const appRemoveTriggerSink = removeTriggerSink;

// Resolves what was typed to a delay the API accepts. An empty field means the last saved one.
function coerceOffDelay(rawValue, fallback) {
    const parsed = parseInt(rawValue, 10);
    if (Number.isFinite(parsed)) {
        return Math.min(3600, Math.max(0, parsed));
    }
    return Number.isFinite(fallback) ? fallback : 60;
}

async function saveOffDelay(boardId, channel, input) {
    input.value = coerceOffDelay(input.value, getTrigger(boardId, channel)?.offDelaySeconds);
    await saveTrigger(boardId, channel, { offDelaySeconds: Number(input.value) });
}

async function saveOnDelay(boardId, channel, input) {
    input.value = Number.isFinite(input.valueAsNumber)
        ? Math.min(3600, Math.max(0, input.valueAsNumber))
        : (getTrigger(boardId, channel)?.onDelaySeconds ?? 0);
    await saveTrigger(boardId, channel, { onDelaySeconds: Number(input.value) });
}

// Sends only what the user changed. The server keeps the rest, which may be newer than what this page shows.
async function saveTrigger(boardId, channel, change) {
    triggersOperationCount++;
    // At once, for the next click. If saving fails, the next refresh brings back what the server has.
    Object.assign(getTrigger(boardId, channel) ?? {}, change);
    try {
        const url = boardId.includes('/')
            ? `./api/triggers/boards/channel?boardId=${encodeURIComponent(boardId)}&channel=${channel}`
            : `./api/triggers/boards/${encodeURIComponent(boardId)}/${channel}`;
        const response = await fetch(url, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ channel, ...change })
        });
        if (!response.ok) {
            const error = await response.json();
            throw new Error(serverText(error.message) || t('relays.update_failed'));
        }
        const container = document.getElementById(`trigger-sink-${boardId.replace(/[^a-zA-Z0-9]/g, '_')}-${channel}`);
        if (container && change.customSinkNames) {
            container.innerHTML = renderSinkChips(boardId, channel, change.customSinkNames, triggerSinksList, false);
        }
        showAlert(t('relays.updated'), 'success', 2000);
    } catch (error) {
        console.error('Error updating trigger:', error);
        showAlert(t('relays.update_failed_because', { error: error.message }), 'danger');
    } finally {
        triggersOperationCount--;
    }
}

// Shows a switched relay without asking the server again
function updateChannelState(boardId, channel, isOn) {
    const trigger = getTrigger(boardId, channel);
    if (!trigger) return;
    trigger.relayState = isOn ? 'On' : 'Off';
    renderTriggers();
}

// Test a trigger relay (multi-board)
async function testTrigger(boardId, channel, on) {
    // Prevent refresh interval from clobbering expanded state during this operation
    triggersOperationCount++;

    try {
        // Use query params for board IDs that contain slashes (e.g., MODBUS:/dev/ttyUSB0)
        const url = boardId.includes('/')
            ? `./api/triggers/boards/test?boardId=${encodeURIComponent(boardId)}&channel=${channel}`
            : `./api/triggers/boards/${encodeURIComponent(boardId)}/${channel}/test`;
        const response = await fetch(url, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ on })
        });

        if (!response.ok) {
            const error = await response.json();
            throw new Error(serverText(error.message) || t('relays.switch_failed'));
        }

        showAlert(t(on ? 'relays.turned_on' : 'relays.turned_off', { number: channel }), 'success', 2000);

        // Update just the affected channel's UI instead of reloading everything
        updateChannelState(boardId, channel, on);
    } catch (error) {
        console.error('Error testing trigger:', error);
        showAlert(t('relays.switch_failed_because', { error: error.message }), 'danger');
    } finally {
        triggersOperationCount--;
    }
}

// Set manual override for a channel (forces relay ON regardless of playback state)
async function setChannelOverride(boardId, channel, on) {
    triggersOperationCount++;

    try {
        const url = `./api/triggers/boards/${encodeURIComponent(boardId)}/${channel}/override`;
        const response = await fetch(url, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ on })
        });

        if (!response.ok) {
            const error = await response.json();
            throw new Error(serverText(error.message) || t('relays.override_failed'));
        }

        showAlert(t(on ? 'relays.override_on' : 'relays.override_off', { number: channel }), 'success', 2000);

        // Update local data and re-render to reflect new state
        const board = triggersData?.boards?.find(b => b.boardId === boardId);
        if (board) {
            const trigger = board.triggers?.find(trigger => trigger.channel === channel);
            if (trigger) {
                trigger.isOverridden = on;
            }
        }
    } catch (error) {
        console.error('Error setting channel override:', error);
        showAlert(t('relays.override_failed_because', { error: error.message }), 'danger');
        // Revert the toggle by reloading
        await loadTriggers();
    } finally {
        triggersOperationCount--;
    }
}

// Reconnect all boards (legacy function for compatibility)
async function reconnectTriggerBoard() {
    try {
        const response = await fetch('./api/triggers/reconnect', {
            method: 'POST'
        });

        if (!response.ok) {
            const error = await response.json();
            throw new Error(serverText(error.message) || t('relays.reconnect_failed'));
        }

        triggersData = await response.json();
        renderTriggers();

        const connectedCount = triggersData.boards.filter(b => b.isConnected).length;
        if (connectedCount === triggersData.boards.length) {
            showAlert(t('relays.all_reconnected'), 'success');
        } else {
            showAlert(t('relays.some_reconnected', { count: connectedCount, total: triggersData.boards.length }), 'warning');
        }
    } catch (error) {
        console.error('Error reconnecting:', error);
        showAlert(t('relays.reconnect_error', { error: error.message }), 'danger');
    }
}

// ── System Settings ──────────────────────────────────────────────

let _bufferPlayerCount = 0;
let _bufferSeconds = 0;
let _systemLoads = 0;
let _mqttSaved = '';

function mqttForm() {
    const value = id => document.getElementById(id).value;
    return {
        enabled: document.getElementById('mqttEnabled').checked,
        host: value('mqttHost'),
        port: Number(value('mqttPort')),
        username: value('mqttUsername'),
        ...(value('mqttPassword') && { password: value('mqttPassword') })
    };
}

// Each language is named in itself, so that everyone finds their own.
function fillLanguages() {
    const select = document.getElementById('language');
    select.replaceChildren(new Option(t('system.language_browser'), ''),
        ...Object.entries(LANGUAGES).map(([code, name]) => new Option(name, code)));
    select.value = getSetting('language') || '';
}

function reloadPage() {
    location.reload();
}

async function loadSystemSettings() {
    fillLanguages();
    // Saving anything but what the server has now would undo changes, such as the connection to the broker.
    const form = document.getElementById('systemForm');
    const error = document.getElementById('systemLoadError');
    const load = ++_systemLoads;
    form.disabled = true;
    error.classList.add('d-none');
    try {
        const [resp, mqttResp] = await Promise.all([fetch('./api/settings/buffer'), fetch('./api/mqtt')]);
        if (!resp.ok || !mqttResp.ok) throw new Error(`${resp.status}, ${mqttResp.status}`);
        const data = await resp.json();
        const mqtt = await mqttResp.json();
        if (load !== _systemLoads) return;

        _bufferPlayerCount = data.playerCount;
        _bufferSeconds = data.bufferSeconds;
        document.getElementById('bufferSlider').value = _bufferSeconds;
        updateBufferMemoryTable();
        document.getElementById('mqttEnabled').checked = mqtt.enabled;
        document.getElementById('mqttHost').value = mqtt.host;
        document.getElementById('mqttPort').value = mqtt.port;
        document.getElementById('mqttUsername').value = mqtt.username;
        document.getElementById('mqttPassword').value = '';
        document.getElementById('mqttPassword').placeholder = mqtt.hasPassword ? t('system.password_unchanged') : '';
        document.getElementById('mqttSaveMessage').textContent = '';
        _mqttSaved = JSON.stringify(mqttForm());
        renderMqttStatus(mqtt);
        form.disabled = false;
    } catch (err) {
        console.error('Failed to load the system settings:', err);
        if (load === _systemLoads) error.classList.remove('d-none');
    }
}

function updateBufferMemoryTable() {
    const slider = document.getElementById('bufferSlider');
    const seconds = parseInt(slider.value, 10);
    document.getElementById('bufferSliderValue').textContent = seconds;

    const rates = [
        { rate: 48000, label: '48 kHz' },
        { rate: 96000, label: '96 kHz' },
        { rate: 192000, label: '192 kHz' }
    ];

    const tbody = document.getElementById('bufferMemoryTableBody');
    while (tbody.firstChild) {
        tbody.removeChild(tbody.firstChild);
    }

    for (const { rate, label } of rates) {
        const perPlayer = (seconds * rate * 2 * 4 / 1048576).toFixed(1);
        const total = (perPlayer * _bufferPlayerCount).toFixed(1);

        const tr = document.createElement('tr');

        const tdRate = document.createElement('td');
        tdRate.textContent = label;
        tr.appendChild(tdRate);

        const tdPer = document.createElement('td');
        tdPer.textContent = perPlayer + ' MB';
        tr.appendChild(tdPer);

        const tdTotal = document.createElement('td');
        tdTotal.textContent = total + ' MB';
        tr.appendChild(tdTotal);

        tbody.appendChild(tr);
    }

    const header = document.getElementById('bufferMemoryTotalHeader');
    header.textContent = t('system.buffer_total', { count: _bufferPlayerCount });

    document.getElementById('bufferSaveMessage').textContent = '';
}

function renderMqttStatus({ enabled, connected, errorMessage }) {
    const status = document.getElementById('mqttStatus');
    const problem = serverText(errorMessage);
    status.textContent = !enabled ? '' : connected ? [t('system.mqtt_connected'), problem].filter(Boolean).join(' ') : problem || t('system.mqtt_connecting');
    status.className = `small mt-2 ${errorMessage ? 'text-danger' : connected ? 'text-success' : 'text-muted'}`;
}

async function showMqttStatus() {
    const response = await fetch('./api/mqtt');
    if (response.ok) renderMqttStatus(await response.json());
}

// Shows below the button how `work` went, which returns the text for success.
async function saveSettings(id, work) {
    if (document.getElementById('systemForm').disabled) return;
    const message = document.getElementById(id);
    const save = async (url, settings) => {
        const response = await fetch(url, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(settings)
        });
        const data = await response.json();
        if (!response.ok) throw new Error(serverText(data.message) || t('system.save_failed'));
        return data;
    };
    try {
        message.textContent = await work(save);
        message.className = 'small text-success';
    } catch (err) {
        message.className = 'small text-danger';
        message.textContent = serverText(err.message);
    }
}

function saveBuffer() {
    return saveSettings('bufferSaveMessage', async save => {
        const bufferSeconds = parseInt(document.getElementById('bufferSlider').value, 10);
        if (bufferSeconds === _bufferSeconds) return t('system.saved');
        const { message } = await save('./api/settings/buffer', { bufferSeconds });
        _bufferSeconds = bufferSeconds;
        return serverText(message);
    });
}

function saveMqtt() {
    return saveSettings('mqttSaveMessage', async save => {
        // Only what was changed here. Another page may have changed the broker since this one was loaded.
        const mqtt = mqttForm();
        if (JSON.stringify(mqtt) !== _mqttSaved) {
            await save('./api/mqtt', mqtt);
            _mqttSaved = JSON.stringify(mqtt);
        }
        // The connection needs a moment.
        setTimeout(showMqttStatus, 2000);
        return t('system.saved');
    });
}
