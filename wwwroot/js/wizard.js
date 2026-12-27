// =============================================================================
// Onboarding Wizard
// =============================================================================
// This module handles the first-time setup wizard for Multi-Room Audio.
// It guides users through device discovery, identification, naming, and player creation.

// Sanitize a string to be a valid player name
// Player names can contain any printable characters except control characters
// This matches the backend validation in PlayerManagerService.ValidatePlayerName()
function sanitizePlayerName(name) {
    if (!name) return '';

    // Remove only control characters (allow international characters, symbols, etc.)
    let sanitized = name.replace(/[\x00-\x1F\x7F]/g, '');

    // Collapse multiple spaces into one
    sanitized = sanitized.replace(/\s+/g, ' ').trim();

    // Limit length to 100 characters (backend limit)
    return sanitized.substring(0, 100);
}

// Parse bus_path into user-friendly USB port hint
// Handles Linux sysfs format: /devices/pci.../usb3/3-2/3-2.4/3-2.4:1.0/sound/card1
// e.g., "3-2.4" → "Port 4"
// e.g., "3-2.1.1" → "Port 1 → Hub Port 1"
function parseUsbPortHint(busPath) {
    if (!busPath) return null;

    // Check if this is a USB device path
    if (!busPath.includes('/usb')) return null;

    // Extract the port segment before /sound/ - format: "{bus}-{port.subport...}:interface"
    // e.g., "/usb3/3-2/3-2.4/3-2.4:1.0/sound/" → "3-2.4"
    const portMatch = busPath.match(/\/(\d+-[\d.]+):[\d.]+\/sound\//);
    if (!portMatch) return null;

    const fullPort = portMatch[1];  // e.g., "3-2.4" or "3-2.1.1"

    // Split by hyphen to get bus and port path
    const hyphenIdx = fullPort.indexOf('-');
    if (hyphenIdx === -1) return null;

    const portPath = fullPort.substring(hyphenIdx + 1);  // e.g., "2.4" or "2.1.1"

    // Split by dots to get port hierarchy
    const parts = portPath.split('.');
    if (parts.length < 2) return null;  // Need at least root.port

    // Skip the root hub port (first part), show the rest
    // "2.4" → ["2", "4"] → "Port 4"
    // "2.1.1" → ["2", "1", "1"] → "Port 1 → Hub Port 1"
    const portParts = parts.slice(1);  // Skip root hub

    if (portParts.length === 0) return null;

    if (portParts.length === 1) {
        return t('common.port', { number: portParts[0] });
    } else {
        // Multi-level: "Port 1 → Hub Port 1"
        let hint = t('common.port', { number: portParts[0] });
        for (let i = 1; i < portParts.length; i++) {
            hint += t('wizard.hub_port', { number: portParts[i] });
        }
        return hint;
    }
}

const Wizard = {
    // Wizard state
    currentStep: 0,
    devices: [],
    deviceState: {},  // deviceId -> { alias, hidden: bool }
    cards: [],        // Sound cards with profiles
    customSinks: [],
    playersToCreate: [],
    playerSelections: new Map(),
    createdDevices: new Set(),
    playerCreationRequests: new Map(),
    finishing: false,
    modal: null,
    triggerBoards: [],     // boards fetched from /api/triggers
    triggersEnabled: false,

    // Step definitions
    // Note: 'cards' step is conditionally shown only if there are cards with multiple profiles
    // Note: 'triggers' step is conditionally shown only if relay boards exist
    STEPS: [
        { id: 'welcome', title: 'wizard.step_welcome' },
        { id: 'cards', title: 'wizard.step_cards' },
        { id: 'identify', title: 'wizard.step_identify' },
        { id: 'sinks', title: 'wizard.step_zones' },
        { id: 'players', title: 'wizard.step_players' },
        { id: 'triggers', title: 'wizard.step_relays' },
        { id: 'complete', title: 'wizard.step_done' }
    ],

    // Initialize wizard
    async init() {
        this.modal = new bootstrap.Modal(document.getElementById('onboardingWizard'), {
            backdrop: 'static',
            keyboard: false
        });

        // Set up event listeners
        document.getElementById('wizardPrev').addEventListener('click', () => this.prevStep());
        document.getElementById('wizardNext').addEventListener('click', () => this.nextStep());
        document.getElementById('wizardSkip').addEventListener('click', () => this.skip());
    },

    // Check if onboarding should be shown
    async shouldShow() {
        try {
            const response = await fetch('./api/onboarding/status');
            const data = await response.json();
            return data.shouldShow;
        } catch (error) {
            console.error('Failed to check onboarding status:', error);
            return false;
        }
    },

    // Show the wizard
    async show() {
        this.currentStep = 0;
        this.devices = [];
        this.deviceState = {};
        this.cards = [];
        this.customSinks = [];
        this.playersToCreate = [];
        this.playerSelections.clear();
        this.createdDevices.clear();
        this.playerCreationRequests.clear();

        // Load cards first so progress indicator shows Cards step if needed
        await this.loadCards();

        // Load existing custom sinks to filter out their master/slave devices
        await this.loadExistingCustomSinks();

        this.renderProgress();
        await this.renderStep(false);
        document.getElementById('onboardingWizard').addEventListener('shown.bs.modal', () => this.focusStep(), { once: true });
        this.modal.show();
    },

    // Load existing custom sinks from the API
    async loadExistingCustomSinks() {
        try {
            const response = await fetch('./api/sinks');
            if (response.ok) {
                // The endpoint returns { sinks, count }, not a bare array - calling map on
                // the envelope threw into the catch below and left customSinks empty
                const data = await response.json();
                const sinks = data.sinks || [];
                // Store sinks with their slaves/masterSink info for filtering
                this.customSinks = sinks.map(s => ({
                    id: s.sinkName || s.name,
                    name: s.sinkName || s.name,
                    type: s.type?.toLowerCase() || 'unknown',
                    description: s.description,
                    slaves: s.slaves || [],
                    masterSink: s.masterSink || null,
                    channelMappings: s.channelMappings,
                    maxChannels: 2,
                    defaultSampleRate: 48000
                }));
            }
        } catch (error) {
            console.warn('Failed to load existing custom sinks:', error);
            // Continue without existing sinks - not fatal
        }
    },

    // Check if a device is used as a master sink or slave by any custom sink
    isDeviceUsedBySink(deviceId) {
        return this.customSinks.some(sink =>
            sink.masterSink === deviceId ||
            (sink.slaves && sink.slaves.includes(deviceId))
        );
    },

    // Hide the wizard
    hide() {
        // Restore main-app chip handlers (defined in app.js).
        if (typeof appAddTriggerSink === 'function') window.addTriggerSink = appAddTriggerSink;
        if (typeof appRemoveTriggerSink === 'function') window.removeTriggerSink = appRemoveTriggerSink;
        this.modal.hide();
    },

    // Skip onboarding
    async skip() {
        try {
            await fetch('./api/onboarding/skip', { method: 'POST' });
            this.hide();
            showAlert(t('wizard.skipped'), 'info');
        } catch (error) {
            console.error('Failed to skip onboarding:', error);
        }
    },

    // Navigate to previous step
    prevStep() {
        if (!this.finishing && this.currentStep > 0) {
            this.currentStep--;
            const step = this.STEPS[this.currentStep].id;
            if ((step === 'cards' && !this.hasMultiProfileCards()) ||
                (step === 'triggers' && !this.triggerBoards.length)) {
                this.currentStep--;
            }
            this.renderProgress();
            return this.renderStep();
        }
    },

    // Navigate to next step
    async nextStep() {
        // Validate and save current step
        const valid = await this.validateStep();
        if (!valid) return;

        if (this.currentStep < this.STEPS.length - 1) {
            this.currentStep++;
            this.renderProgress();
            await this.renderStep();
        } else {
            // Complete wizard
            await this.complete();
        }
    },

    // Validate current step before proceeding
    async validateStep() {
        const step = this.STEPS[this.currentStep];

        switch (step.id) {
            case 'cards':
                // Clear devices cache when leaving cards step so they reload with new profiles
                this.devices = [];
                return true;
            case 'identify':
                // Save aliases when leaving identify step
                await this.saveAliases();
                return true;
            case 'players':
                // Collect player creation data
                this.collectPlayersToCreate();
                return true;
            default:
                return true;
        }
    },

    // Render progress indicator
    renderProgress() {
        const container = document.getElementById('wizardProgress');
        const showCards = this.hasMultiProfileCards();
        const showTriggers = this.triggerBoards.length > 0;

        // Filter steps - hide cards step if no multi-profile cards; hide triggers step if no boards
        const visibleSteps = this.STEPS.filter(step =>
            (step.id !== 'cards' || showCards) &&
            (step.id !== 'triggers' || showTriggers)
        );

        container.innerHTML = visibleSteps.map((step, displayIndex) => {
            // Find actual index in STEPS array to compare with currentStep
            const actualIndex = this.STEPS.findIndex(s => s.id === step.id);
            let stateClass = '';
            if (actualIndex < this.currentStep) stateClass = 'completed';
            else if (actualIndex === this.currentStep) stateClass = 'active';

            return `
                <li class="wizard-step ${stateClass}" ${stateClass === 'active' ? 'aria-current="step"' : ''}>
                    <div class="wizard-step-indicator" aria-hidden="true">
                        ${actualIndex < this.currentStep ? '<i class="fas fa-check"></i>' : displayIndex + 1}
                    </div>
                    <div class="wizard-step-label">${th(step.title)}</div>
                </li>
            `;
        }).join('');
    },

    // Render current step content
    async renderStep(focus = true) {
        const step = this.STEPS[this.currentStep];
        const content = document.getElementById('wizardContent');
        const prevBtn = document.getElementById('wizardPrev');
        const nextBtn = document.getElementById('wizardNext');
        const skipBtn = document.getElementById('wizardSkip');

        // Update button states
        prevBtn.style.display = this.currentStep > 0 ? 'inline-block' : 'none';
        skipBtn.style.display = this.currentStep < this.STEPS.length - 1 ? 'inline-block' : 'none';

        // Update next button text
        if (this.currentStep === this.STEPS.length - 1) {
            nextBtn.textContent = t('wizard.finish');
        } else if (this.currentStep === this.STEPS.length - 2) {
            nextBtn.textContent = t('wizard.create_players');
        } else {
            nextBtn.textContent = t('wizard.continue');
        }

        // Render step content
        switch (step.id) {
            case 'welcome':
                content.innerHTML = this.renderWelcome();
                break;
            case 'cards':
                // Load cards if not already loaded
                if (this.cards.length === 0) {
                    await this.loadCards();
                }
                if (step !== this.STEPS[this.currentStep]) return;
                // Skip cards step if no multi-profile cards
                if (!this.hasMultiProfileCards()) {
                    this.currentStep++;
                    this.renderProgress();
                    await this.renderStep(focus);
                    return;
                }
                content.innerHTML = this.renderCards();
                break;
            case 'identify':
                content.innerHTML = this.renderIdentify();
                // Load devices if not already loaded
                if (this.devices.length === 0) {
                    await this.loadDevicesForIdentify();
                }
                break;
            case 'sinks':
                content.innerHTML = this.renderSinks();
                break;
            case 'players':
                content.innerHTML = this.renderPlayers();
                break;
            case 'triggers':
                await this.loadTriggerBoards();
                if (step !== this.STEPS[this.currentStep]) return;
                if (this.triggerBoards.length === 0) {
                    // No relay boards configured — skip this step entirely.
                    this.currentStep++;
                    this.renderProgress();
                    await this.renderStep(focus);
                    return;
                }
                this.renderProgress(); // Only now it is known that there are boards.
                content.innerHTML = this.renderTriggers();
                break;
            case 'complete':
                content.innerHTML = this.renderComplete();
                break;
        }
        if (focus && step === this.STEPS[this.currentStep]) this.focusStep();
    },

    focusStep() {
        const content = document.getElementById('wizardContent');
        const heading = content.querySelector('h2, h3, h4');
        if (heading) {
            content.scrollTop = 0;
            heading.tabIndex = -1;
            heading.focus({ preventScroll: true });
        }
    },

    // Step 1: Welcome
    renderWelcome() {
        return `
            <div class="text-center py-4">
                <i class="fas fa-music fa-4x text-primary mb-4"></i>
                <h2>${th('wizard.welcome')}</h2>
                <p class="text-muted lead mb-4">
                    ${th('wizard.welcome_text')}
                </p>
                <ul class="list-unstyled text-start mx-auto" style="max-width: 400px;">
                    <li class="mb-2"><i class="fas fa-check text-success me-2"></i>${th('wizard.welcome_identify')}</li>
                    <li class="mb-2"><i class="fas fa-check text-success me-2"></i>${th('wizard.welcome_name')}</li>
                    <li class="mb-2"><i class="fas fa-check text-success me-2"></i>${th('wizard.welcome_players')}</li>
                </ul>
            </div>
        `;
    },

    // Check if there are cards with multiple available profiles
    hasMultiProfileCards() {
        return this.cards.some(card => {
            const availableProfiles = card.profiles.filter(p => p.isAvailable);
            return availableProfiles.length > 1;
        });
    },

    // Load sound cards from API
    async loadCards() {
        try {
            const response = await fetch('./api/cards');
            if (!response.ok) {
                console.warn('Failed to load cards:', response.status);
                this.cards = [];
                return;
            }
            const data = await response.json();
            this.cards = data.cards || [];
        } catch (error) {
            console.error('Failed to load cards:', error);
            this.cards = [];
        }
    },

    // Step 2: Sound Card Profiles (only shown if multi-profile cards exist)
    renderCards() {
        // Filter to cards with multiple available profiles
        const multiProfileCards = this.cards.filter(card => {
            const availableProfiles = card.profiles.filter(p => p.isAvailable);
            return availableProfiles.length > 1;
        });

        const cardHtml = multiProfileCards.map(card => {
            const availableProfiles = card.profiles.filter(p => p.isAvailable);

            const profileOptions = availableProfiles.map(profile => {
                const isActive = profile.name === card.activeProfile;
                // Create a friendly description
                let label = profile.description || profile.name;
                if (profile.sinks > 0 || profile.sources > 0) {
                    const parts = [];
                    if (profile.sinks > 0) parts.push(t('cards.outputs', { count: profile.sinks }));
                    if (profile.sources > 0) parts.push(t('cards.inputs', { count: profile.sources }));
                    label += ` (${parts.join(', ')})`;
                }
                return `<option value="${escapeHtml(profile.name)}" ${isActive ? 'selected' : ''}>${escapeHtml(label)}</option>`;
            }).join('');

            // Find active profile description
            const activeProfile = availableProfiles.find(p => p.name === card.activeProfile);
            const activeDesc = activeProfile?.description || card.activeProfile;

            // Get bus type icon for the card
            const busType = getCardBusType(card.name, card.activeProfile);
            const busIcon = getBusTypeIcon(busType);
            const busLabel = getBusTypeLabel(busType);

            return `
                <div class="card mb-3" id="card-${card.index}">
                    <div class="card-body">
                        <div class="d-flex flex-wrap justify-content-between align-items-start gap-1 mb-2">
                            <div>
                                <h6 class="mb-1">
                                    <i class="${busIcon} text-primary me-2" title="${busLabel}"></i>
                                    ${escapeHtml(card.description || card.name)}
                                </h6>
                                <small class="text-muted">${escapeHtml(card.driver)}</small>
                            </div>
                            <span class="badge bg-secondary text-truncate mw-100" id="card-status-${card.index}">
                                ${escapeHtml(activeDesc)}
                            </span>
                        </div>

                        <div class="mb-2">
                            <label class="form-label small text-muted mb-1" for="profile-select-${card.index}">${th('cards.audio_profile')}</label>
                            <select class="form-select"
                                    id="profile-select-${card.index}"
                                    onchange="Wizard.setCardProfile('${escapeJsString(card.name)}', this.value, ${card.index})">
                                ${profileOptions}
                            </select>
                        </div>

                        <div id="card-message-${card.index}" class="small"></div>
                    </div>
                </div>
            `;
        }).join('');

        return `
            <div>
                <h4><i class="fas fa-sd-card me-2"></i>${th('wizard.cards_title')}</h4>
                <p class="text-muted">
                    ${th('wizard.cards_text')}
                </p>

                <div class="alert alert-info mb-3">
                    <i class="fas fa-info-circle me-2"></i>
                    <strong>${th('wizard.tip')}</strong> ${th('wizard.cards_tip')}
                </div>

                <div id="wizardCardsList">
                    ${cardHtml}
                </div>
            </div>
        `;
    },

    // Set a card's profile
    async setCardProfile(cardName, profileName, cardIndex) {
        const select = document.getElementById(`profile-select-${cardIndex}`);
        const statusBadge = document.getElementById(`card-status-${cardIndex}`);
        const messageDiv = document.getElementById(`card-message-${cardIndex}`);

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
            const card = this.cards.find(c => c.name === cardName);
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

        } catch (error) {
            console.error('Failed to set card profile:', error);
            if (messageDiv) {
                messageDiv.innerHTML = `<i class="fas fa-exclamation-triangle me-1"></i>${escapeHtml(serverText(error.message))}`;
                messageDiv.className = 'small text-danger';
            }
            // Revert select to previous value
            const card = this.cards.find(c => c.name === cardName);
            if (select && card) {
                select.value = card.activeProfile;
            }
        } finally {
            if (select) select.disabled = false;
        }
    },

    // Step 3: Identify Devices (combines discovery and naming)
    renderIdentify() {
        // Show loading state if devices not loaded yet
        if (this.devices.length === 0) {
            return `
                <div>
                    <h4><i class="fas fa-headphones me-2"></i>${th('wizard.identify_title')}</h4>
                    <p class="text-muted">
                        ${th('wizard.identify_text')}
                    </p>

                    <div id="wizardIdentifyList" class="list-group mb-3">
                        <div class="text-center py-4">
                            <div class="spinner-border text-primary" role="status">
                                <span class="visually-hidden">${th('common.loading')}</span>
                            </div>
                            <p class="text-muted mt-2">${th('wizard.discovering')}</p>
                        </div>
                    </div>
                </div>
            `;
        }

        // device.name already carries the correct name from the PulseAudio sink description,
        // but two identical cards share it, so add the card number when it repeats.
        // (card.index is the PulseAudio card index, a different numbering system from
        // device.cardIndex - don't look one up by the other.)
        const deviceLabel = makeCardDisambiguator(this.devices, d => d.name, d => d.cardIndex);

        const deviceHtml = this.devices.map(device => {
            const isHidden = this.deviceState[device.id]?.hidden || device.hidden || false;
            const alias = this.deviceState[device.id]?.alias || device.alias || '';
            const portHint = parseUsbPortHint(device.identifiers?.busPath);
            const displayName = deviceLabel(device);

            return `
                <div class="list-group-item position-relative ${isHidden ? 'device-hidden' : ''}" id="device-row-${escapeHtml(device.id)}">
                    ${isHidden ? '<div class="device-hidden-overlay"></div>' : ''}
                    <div class="d-flex justify-content-between align-items-start">
                        <div class="flex-grow-1 me-3">
                            <h6 class="mb-1">
                                ${escapeHtml(displayName)}
                                ${device.isDefault ? '<span class="badge bg-primary ms-2">' + th('wizard.default') + '</span>' : ''}
                                ${isHidden ? '<span class="badge bg-secondary ms-2">' + th('wizard.hidden') + '</span>' : ''}
                            </h6>
                            <small class="text-muted d-block">${th('common.channels', { count: device.maxChannels })}, ${formatSampleRate(device.defaultSampleRate)}${portHint ? ` · <i class="fab fa-usb"></i> ${portHint}` : ''}</small>
                            <div class="input-group input-group-sm mt-2 alias-input-group">
                                <input type="text" class="form-control"
                                       placeholder="${th('wizard.name_example')}" aria-label="${th('wizard.name_for', { name: device.alias || device.name })}"
                                       id="alias-${escapeHtml(device.id)}"
                                       value="${escapeHtml(alias)}"
                                       ${isHidden ? 'disabled' : ''}
                                       onchange="Wizard.setAlias('${escapeJsString(device.id)}', this.value)"
                                       onkeydown="Wizard.handleAliasKeydown(event, '${escapeJsString(device.id)}', this)">
                            </div>
                        </div>
                        <div class="btn-group-vertical">
                            <button class="btn btn-outline-primary btn-sm"
                                    onclick="Wizard.playTestTone('${escapeJsString(device.id)}')"
                                    id="tone-btn-${escapeHtml(device.id)}"
                                    ${isHidden ? 'disabled' : ''}>
                                <i class="fas fa-volume-up me-1"></i>${th('wizard.test')}
                            </button>
                            <button class="btn ${isHidden ? 'btn-secondary' : 'btn-outline-secondary'} btn-sm"
                                    onclick="Wizard.toggleHidden('${escapeJsString(device.id)}')"
                                    id="hide-btn-${escapeHtml(device.id)}">
                                <i class="fas fa-${isHidden ? 'eye' : 'eye-slash'} me-1"></i>${isHidden ? th('wizard.show') : th('wizard.hide')}
                            </button>
                        </div>
                    </div>
                </div>
            `;
        }).join('');

        const hiddenCount = this.devices.filter(d => this.deviceState[d.id]?.hidden || d.hidden).length;

        return `
            <div>
                <h4><i class="fas fa-headphones me-2"></i>${th('wizard.identify_title')}</h4>
                <p class="text-muted">
                    ${th('wizard.identify_text')}
                </p>

                <div id="wizardIdentifyList" class="list-group mb-3">
                    ${deviceHtml}
                </div>

                <button class="btn btn-outline-secondary btn-sm mb-3" onclick="Wizard.refreshDevicesForIdentify()">
                    <i class="fas fa-sync-alt me-1"></i>${th('wizard.refresh')}
                </button>

                ${hiddenCount > 0 ? `
                    <div class="alert alert-info mb-0">
                        <i class="fas fa-info-circle me-2"></i>
                        ${th('wizard.hidden_note', { count: hiddenCount })}
                    </div>
                ` : ''}
            </div>
        `;
    },

    // Autofill stops for a field once the user types in it
    remapNameEdited: false,
    remapDescEdited: false,

    // Called from the remap name/description inputs' oninput handlers
    markRemapFieldEdited(field) {
        if (field === 'name') this.remapNameEdited = true;
        else if (field === 'desc') this.remapDescEdited = true;
    },

    // Regenerate the default remap name/description from the current master device and
    // channels, leaving alone whichever fields the user has already typed in.
    autofillRemapNaming() {
        if (this.remapNameEdited && this.remapDescEdited) return;

        const masterSelect = document.getElementById('wizardRemapMaster');
        const masterLabel = masterSelect?.selectedOptions[0]?.dataset?.label;
        if (!masterLabel) return;

        const isMono = document.getElementById('wizardOutputModeMono')?.checked;
        const channels = isMono
            ? [document.getElementById('wizardRemapMono')?.value]
            : [
                document.getElementById('wizardRemapLeft')?.value,
                document.getElementById('wizardRemapRight')?.value
            ];

        // Sink names share one PulseAudio namespace with hardware sinks
        const taken = [
            ...this.customSinks.map(sink => sink.name),
            ...this.devices.map(d => d.id)
        ];
        const defaults = buildRemapSinkDefaults(masterLabel, channels, taken);
        if (!defaults.name) return;

        if (!this.remapNameEdited) document.getElementById('wizardRemapName').value = defaults.name;
        if (!this.remapDescEdited) document.getElementById('wizardRemapDesc').value = defaults.description;
    },

    // Step 3: Zones (optional)
    renderSinks() {
        // A freshly rendered form starts with both fields eligible for autofill again
        this.remapNameEdited = false;
        this.remapDescEdited = false;

        // Build device checkboxes for combine sink (exclude hidden devices)
        const visibleDevices = this.devices.filter(d =>
            !d.id.includes('.monitor') &&
            !(this.deviceState[d.id]?.hidden || d.hidden)
        );
        const sinkDeviceLabel = makeCardDisambiguator(
            visibleDevices,
            d => this.deviceState[d.id]?.alias || d.alias || d.name,
            d => d.cardIndex
        );
        const deviceCheckboxes = visibleDevices
            .map(d => `
                <div class="form-check">
                    <input class="form-check-input" type="checkbox"
                           value="${escapeHtml(d.id)}"
                           id="wizard-combine-${escapeHtml(d.id)}">
                    <label class="form-check-label" for="wizard-combine-${escapeHtml(d.id)}">
                        ${escapeHtml(sinkDeviceLabel(d))}
                    </label>
                </div>
            `).join('');

        // Build device options for remap sink (exclude hidden and remap sinks)
        const multiChannelDevices = visibleDevices.filter(d => d.maxChannels >= 4 && d.sinkType !== 'Remap');
        const deviceOptions = multiChannelDevices.map(d => `
            <option value="${escapeHtml(d.id)}" data-channels="${d.maxChannels}"
                    data-label="${escapeHtml(sinkDeviceLabel(d))}">
                ${th('common.with_channels', { name: sinkDeviceLabel(d), count: d.maxChannels })}
            </option>
        `).join('');

        // Build created sinks list
        const sinksListHtml = this.customSinks.length > 0
            ? this.customSinks.map(sink => `
                <div class="list-group-item d-flex justify-content-between align-items-center">
                    <div>
                        <strong>${escapeHtml(sink.name)}</strong>
                        <span class="badge bg-${sink.type === 'combine' ? 'info' : 'secondary'} ms-2">
                            ${th(`zones.type.${sink.type}`)}
                        </span>
                        <small class="text-muted d-block">${escapeHtml(sink.description || '')}</small>
                    </div>
                    <div class="btn-group btn-group-sm">
                        <button class="btn btn-outline-primary"
                                id="sink-tone-btn-${escapeHtml(sink.name)}"
                                onclick="Wizard.playTestToneForSink('${escapeJsString(sink.name)}')"
                                title="${th('common.test_tone')}">
                            <i class="fas fa-volume-up"></i>
                        </button>
                        <button class="btn btn-outline-danger" title="${th('wizard.zone_remove_title')}"
                                onclick="Wizard.removeCustomSink('${escapeJsString(sink.id)}')">
                            <i class="fas fa-trash"></i>
                        </button>
                    </div>
                </div>
            `).join('')
            : '<div class="list-group-item text-center text-muted py-3">' + th('wizard.zones_none') + '</div>';

        return `
            <div>
                <h4><i class="fas fa-layer-group me-2"></i>${th('wizard.zones_title')}</h4>
                <p class="text-muted">
                    ${th('wizard.zones_text')} <strong>${th('wizard.zones_optional')}</strong> ${th('wizard.zones_skip')}
                </p>

                <!-- Combine Sink Section -->
                <div class="card mb-3">
                    <button type="button" class="card-header d-flex justify-content-between align-items-center w-100 text-start text-body border-0 border-bottom"
                            data-bs-toggle="collapse" data-bs-target="#combineSinkSection"
                            aria-expanded="false" aria-controls="combineSinkSection">
                        <span><i class="fas fa-layer-group text-info me-2"></i><strong>${th('zones.combine')}</strong></span>
                        <i class="fas fa-chevron-down"></i>
                    </button>
                    <div class="collapse" id="combineSinkSection">
                        <div class="card-body">
                            <div class="alert alert-light border mb-3">
                                <i class="fas fa-lightbulb text-warning me-2"></i>
                                <strong>${th('wizard.what_is_this')}</strong> ${th('wizard.combine_text')}
                            </div>

                            <div class="row">
                                <div class="col-md-6">
                                    <div class="mb-3">
                                        <label class="form-label" for="wizardCombineName">${th('zones.name')} <span class="text-danger">*</span></label>
                                        <input type="text" class="form-control" id="wizardCombineName"
                                               placeholder="kitchen_dining">
                                        <small class="text-muted">${th('zones.name_hint')}</small>
                                    </div>
                                    <div class="mb-3">
                                        <label class="form-label" for="wizardCombineDesc">${th('zones.description')}</label>
                                        <input type="text" class="form-control" id="wizardCombineDesc"
                                               placeholder="${th('zones.combine_example')}">
                                    </div>
                                </div>
                                <div class="col-md-6">
                                    <label class="form-label">${th('zones.select_outputs')} <span class="text-danger">*</span></label>
                                    <div class="border rounded p-2" style="max-height: 150px; overflow-y: auto;">
                                        ${deviceCheckboxes || '<div class="text-muted">' + th('zones.no_outputs') + '</div>'}
                                    </div>
                                    <small class="text-muted">${th('zones.at_least_two')}</small>
                                </div>
                            </div>

                            <div id="wizardCombineError" class="alert alert-danger d-none mb-3"></div>
                            <div id="wizardCombineSuccess" class="alert alert-success d-none mb-3"></div>

                            <button class="btn btn-info" onclick="Wizard.createCombineSink()">
                                <i class="fas fa-plus me-1"></i>${th('zones.combine_create')}
                            </button>
                        </div>
                    </div>
                </div>

                <!-- Remap Sink Section -->
                <div class="card mb-3">
                    <button type="button" class="card-header d-flex justify-content-between align-items-center w-100 text-start text-body border-0 border-bottom"
                            data-bs-toggle="collapse" data-bs-target="#remapSinkSection"
                            aria-expanded="false" aria-controls="remapSinkSection">
                        <span><i class="fas fa-random text-secondary me-2"></i><strong>${th('zones.remap')}</strong></span>
                        <i class="fas fa-chevron-down"></i>
                    </button>
                    <div class="collapse" id="remapSinkSection">
                        <div class="card-body">
                            <div class="alert alert-light border mb-3">
                                <i class="fas fa-lightbulb text-warning me-2"></i>
                                <strong>${th('wizard.what_is_this')}</strong> ${th('wizard.remap_text')}
                            </div>

                            ${multiChannelDevices.length === 0 ? `
                                <div class="alert alert-secondary">
                                    <i class="fas fa-info-circle me-2"></i>
                                    ${th('wizard.remap_none')}
                                </div>
                            ` : `
                                <div class="row">
                                    <div class="col-md-6">
                                        <div class="mb-3">
                                            <label class="form-label" for="wizardRemapName">${th('zones.name')} <span class="text-danger">*</span></label>
                                            <input type="text" class="form-control" id="wizardRemapName"
                                                   placeholder="surround_rear"
                                                   oninput="Wizard.markRemapFieldEdited('name')">
                                            <small class="text-muted">${th('zones.name_hint')}</small>
                                        </div>
                                        <div class="mb-3">
                                            <label class="form-label" for="wizardRemapDesc">${th('zones.description')}</label>
                                            <input type="text" class="form-control" id="wizardRemapDesc"
                                                   placeholder="${th('zones.remap_example')}"
                                                   oninput="Wizard.markRemapFieldEdited('desc')">
                                        </div>
                                        <div class="mb-3">
                                            <label class="form-label" for="wizardRemapMaster">${th('zones.master')} <span class="text-danger">*</span></label>
                                            <select class="form-select" id="wizardRemapMaster"
                                                    onchange="Wizard.updateRemapChannels(); Wizard.updateBasicRemaps()">
                                                <option value="">${th('common.select_device')}</option>
                                                ${deviceOptions}
                                            </select>
                                        </div>
                                    </div>
                                    <div class="col-md-6">
                                        <div class="mb-3">
                                            <label class="form-label">${th('zones.output_mode')}</label>
                                            <div class="btn-group w-100 mb-3" role="group">
                                                <input type="radio" class="btn-check" name="wizardOutputMode" id="wizardOutputModeMono" value="mono" onchange="Wizard.updateRemapChannels()">
                                                <label class="btn btn-outline-primary" for="wizardOutputModeMono">${th('zones.mono')}</label>
                                                <input type="radio" class="btn-check" name="wizardOutputMode" id="wizardOutputModeStereo" value="stereo" checked onchange="Wizard.updateRemapChannels()">
                                                <label class="btn btn-outline-primary" for="wizardOutputModeStereo">${th('zones.stereo')}</label>
                                            </div>
                                        </div>
                                        <div id="wizardChannelPicker">
                                            <!-- Populated dynamically by updateRemapChannels() -->
                                        </div>
                                    </div>
                                </div>

                                <div id="wizardBasicRemaps"></div>
                                <div id="wizardRemapError" class="alert alert-danger d-none mb-3"></div>
                                <div id="wizardRemapSuccess" class="alert alert-success d-none mb-3"></div>

                                <button class="btn btn-secondary" onclick="Wizard.createRemapSink()">
                                    <i class="fas fa-plus me-1"></i>${th('zones.remap_create')}
                                </button>
                            `}
                        </div>
                    </div>
                </div>

                <!-- Created Sinks -->
                <h5 class="mt-4"><i class="fas fa-check-circle text-success me-2"></i>${th('wizard.zones_created')}</h5>
                <div id="wizardSinksList" class="list-group">
                    ${sinksListHtml}
                </div>
            </div>
        `;
    },

    updateBasicRemaps() {
        const select = document.getElementById('wizardRemapMaster');
        if (!select) return;
        const master = this.devices.find(d => d.id === select.value);
        const pairs = basicRemapPairs(master, select.selectedOptions[0]?.dataset.label, this.customSinks, this.devices);
        renderBasicRemaps(document.getElementById('wizardBasicRemaps'), pairs, created => {
            for (const sink of created) {
                this.customSinks.push({
                    ...sink, id: sink.name, type: 'remap', slaves: [], maxChannels: 2, defaultSampleRate: 48000
                });
            }
            this.updateSinksList();
            this.autofillRemapNaming();
        });
    },

    // Update channel options based on selected master device and output mode
    updateRemapChannels() {
        const masterSelect = document.getElementById('wizardRemapMaster');
        const channelPicker = document.getElementById('wizardChannelPicker');

        if (!masterSelect || !channelPicker) return;

        const isMono = document.getElementById('wizardOutputModeMono')?.checked;
        const selectedOption = masterSelect.selectedOptions[0];
        const channelCount = parseInt(selectedOption?.dataset?.channels || '2');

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
                { value: 'front-right', label: t('channels.front_right') },
                { value: 'rear-left', label: t('channels.rear_left') },
                { value: 'rear-right', label: t('channels.rear_right') }
            ];
        }

        const optionsHtml = channelOptions.map(ch =>
            `<option value="${ch.value}">${ch.label}</option>`
        ).join('');

        if (isMono) {
            channelPicker.innerHTML = `
                <div class="mb-3">
                    <label class="form-label" for="wizardRemapMono">${th('zones.source_channel')}</label>
                    <div class="d-flex align-items-center">
                        <select class="form-select" id="wizardRemapMono"
                                onchange="Wizard.autofillRemapNaming()">
                            ${optionsHtml}
                        </select>
                        <button class="btn btn-outline-primary btn-sm ms-2"
                                id="wizardRemapMonoTestBtn"
                                onclick="Wizard.playRemapChannelTestTone('mono')"
                                title="${th('common.test_tone')}">
                            <i class="fas fa-volume-up"></i>
                        </button>
                    </div>
                </div>
            `;
            document.getElementById('wizardRemapMono').value = 'front-left';
        } else {
            channelPicker.innerHTML = `
                <div class="mb-3">
                    <label class="form-label" for="wizardRemapLeft">${th('zones.left_channel')}</label>
                    <div class="d-flex align-items-center">
                        <select class="form-select" id="wizardRemapLeft"
                                onchange="Wizard.autofillRemapNaming()">
                            ${optionsHtml}
                        </select>
                        <button class="btn btn-outline-primary btn-sm ms-2"
                                id="wizardRemapLeftTestBtn"
                                onclick="Wizard.playRemapChannelTestTone('left')"
                                title="${th('common.test_tone')}">
                            <i class="fas fa-volume-up"></i>
                        </button>
                    </div>
                </div>
                <div class="mb-3">
                    <label class="form-label" for="wizardRemapRight">${th('zones.right_channel')}</label>
                    <div class="d-flex align-items-center">
                        <select class="form-select" id="wizardRemapRight"
                                onchange="Wizard.autofillRemapNaming()">
                            ${optionsHtml}
                        </select>
                        <button class="btn btn-outline-primary btn-sm ms-2"
                                id="wizardRemapRightTestBtn"
                                onclick="Wizard.playRemapChannelTestTone('right')"
                                title="${th('common.test_tone')}">
                            <i class="fas fa-volume-up"></i>
                        </button>
                    </div>
                </div>
            `;
            document.getElementById('wizardRemapLeft').value = 'front-left';
            document.getElementById('wizardRemapRight').value = 'front-right';
        }

        this.autofillRemapNaming();
    },

    // Create a combine sink
    async createCombineSink() {
        const nameInput = document.getElementById('wizardCombineName');
        const descInput = document.getElementById('wizardCombineDesc');
        const errorDiv = document.getElementById('wizardCombineError');
        const successDiv = document.getElementById('wizardCombineSuccess');

        // Reset messages
        errorDiv.classList.add('d-none');
        successDiv.classList.add('d-none');

        const name = nameInput.value.trim();
        const description = descInput.value.trim();

        // Get selected devices
        const checkboxes = document.querySelectorAll('[id^="wizard-combine-"]:checked');
        const slaves = Array.from(checkboxes).map(cb => cb.value);

        // Validation
        if (!name) {
            errorDiv.textContent = t('zones.enter_name');
            errorDiv.classList.remove('d-none');
            nameInput.focus();
            return;
        }

        if (!/^[a-zA-Z0-9_-]+$/.test(name)) {
            errorDiv.textContent = t('zones.name_invalid');
            errorDiv.classList.remove('d-none');
            nameInput.focus();
            return;
        }

        if (slaves.length < 2) {
            errorDiv.textContent = t('zones.select_two');
            errorDiv.classList.remove('d-none');
            return;
        }

        try {
            const response = await fetch('./api/sinks/combine', {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ name, description: description || null, slaves })
            });

            const result = await response.json();

            if (!response.ok) {
                throw new Error(serverText(result.message || result.detail) || t('zones.combine_failed'));
            }

            // Add to custom sinks list (include slaves for filtering)
            this.customSinks.push({
                id: result.sinkName || name,
                name: result.sinkName || name,
                type: 'combine',
                description: description,
                slaves: slaves,
                masterSink: null,
                maxChannels: 2,
                defaultSampleRate: 48000
            });

            // Show success and clear form
            successDiv.innerHTML = `<i class="fas fa-check me-2"></i>${th('zones.created', { name })}`;
            successDiv.classList.remove('d-none');
            nameInput.value = '';
            descInput.value = '';
            checkboxes.forEach(cb => cb.checked = false);

            // Update the sinks list
            this.updateSinksList();

        } catch (error) {
            errorDiv.textContent = serverText(error.message);
            errorDiv.classList.remove('d-none');
        }
    },

    // Create a remap sink
    async createRemapSink() {
        const nameInput = document.getElementById('wizardRemapName');
        const descInput = document.getElementById('wizardRemapDesc');
        const masterSelect = document.getElementById('wizardRemapMaster');
        const errorDiv = document.getElementById('wizardRemapError');
        const successDiv = document.getElementById('wizardRemapSuccess');

        // Reset messages
        errorDiv.classList.add('d-none');
        successDiv.classList.add('d-none');

        const name = nameInput.value.trim();
        const description = descInput.value.trim();
        const masterSink = masterSelect.value;
        const isMono = document.getElementById('wizardOutputModeMono')?.checked;

        // Validation
        if (!name) {
            errorDiv.textContent = t('zones.enter_name');
            errorDiv.classList.remove('d-none');
            nameInput.focus();
            return;
        }

        if (!/^[a-zA-Z0-9_-]+$/.test(name)) {
            errorDiv.textContent = t('zones.name_invalid');
            errorDiv.classList.remove('d-none');
            nameInput.focus();
            return;
        }

        if (!masterSink) {
            errorDiv.textContent = t('zones.select_master');
            errorDiv.classList.remove('d-none');
            return;
        }

        let channels, channelMappings;
        if (isMono) {
            const monoChannel = document.getElementById('wizardRemapMono').value;
            channels = 1;
            channelMappings = [
                { outputChannel: 'mono', masterChannel: monoChannel }
            ];
        } else {
            const leftChannel = document.getElementById('wizardRemapLeft').value;
            const rightChannel = document.getElementById('wizardRemapRight').value;
            channels = 2;
            channelMappings = [
                { outputChannel: 'front-left', masterChannel: leftChannel },
                { outputChannel: 'front-right', masterChannel: rightChannel }
            ];
        }

        try {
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

            const result = await response.json();

            if (!response.ok) {
                throw new Error(serverText(result.message || result.detail) || t('zones.remap_failed'));
            }

            // Add to custom sinks list (include masterSink for filtering)
            this.customSinks.push({
                id: result.sinkName || name,
                name: result.sinkName || name,
                type: 'remap',
                description: description,
                slaves: [],
                masterSink: masterSink,
                channelMappings,
                maxChannels: isMono ? 1 : 2,
                defaultSampleRate: 48000
            });

            // Show success and clear form
            successDiv.innerHTML = `<i class="fas fa-check me-2"></i>${th('zones.created', { name })}`;
            successDiv.classList.remove('d-none');
            nameInput.value = '';
            descInput.value = '';
            masterSelect.value = '';
            this.updateBasicRemaps();
            this.remapNameEdited = false;
            this.remapDescEdited = false;

            // Update the sinks list
            this.updateSinksList();

        } catch (error) {
            errorDiv.textContent = serverText(error.message);
            errorDiv.classList.remove('d-none');
        }
    },

    // Update the created sinks list display
    updateSinksList() {
        const listDiv = document.getElementById('wizardSinksList');
        if (!listDiv) return;

        if (this.customSinks.length === 0) {
            listDiv.innerHTML = '<div class="list-group-item text-center text-muted py-3">' + th('wizard.zones_none') + '</div>';
            return;
        }

        listDiv.innerHTML = this.customSinks.map(sink => `
            <div class="list-group-item d-flex justify-content-between align-items-center">
                <div>
                    <strong>${escapeHtml(sink.name)}</strong>
                    <span class="badge bg-${sink.type === 'combine' ? 'info' : 'secondary'} ms-2">
                        ${th(`zones.type.${sink.type}`)}
                    </span>
                    <small class="text-muted d-block">${escapeHtml(sink.description || '')}</small>
                </div>
                <button class="btn btn-outline-danger btn-sm"
                        onclick="Wizard.removeCustomSink('${escapeJsString(sink.id)}')"
                        title="${th('wizard.zone_remove_title')}">
                    <i class="fas fa-trash"></i>
                </button>
            </div>
        `).join('');
    },

    // Remove a custom sink
    async removeCustomSink(sinkId) {
        if (!await showConfirm(t('wizard.zone_remove'), t('wizard.zone_remove_confirm', { name: sinkId }), t('common.remove'), 'btn-danger')) {
            return;
        }

        try {
            // Try to unload from PulseAudio
            const response = await fetch(`./api/sinks/${encodeURIComponent(sinkId)}`, {
                method: 'DELETE'
            });

            // Remove from local list regardless of API result
            this.customSinks = this.customSinks.filter(s => s.id !== sinkId);
            this.updateSinksList();

            if (!response.ok) {
                console.warn('Sink may not have been unloaded from PulseAudio');
            }
        } catch (error) {
            console.error('Error removing sink:', error);
            // Still remove from local list
            this.customSinks = this.customSinks.filter(s => s.id !== sinkId);
            this.updateSinksList();
        }
        this.updateBasicRemaps();
    },

    // Step 4: Create Players
    renderPlayers() {
        // Combine devices and custom sinks, excluding:
        // - Duplicates: /api/devices already carries every loaded custom sink under the same
        //   id, so without this a loaded sink renders twice - two checkboxes sharing one DOM
        //   id, and collectPlayersToCreate() submitting the player twice. Sinks created in
        //   this session have not reached /api/devices yet, so they still come through
        //   customSinks.
        // - Hidden devices
        // - Devices used as master/slave by custom sinks (use the sink instead)
        const seen = new Set();
        const allDevices = [...this.devices, ...this.customSinks].filter(d => {
            if (seen.has(d.id)) return false;
            seen.add(d.id);
            return !(this.deviceState[d.id]?.hidden || d.hidden) &&
                   !this.isDeviceUsedBySink(d.id);
        });

        const playerHtml = allDevices.filter(device => !this.createdDevices.has(device.id)).map(device => {
            const alias = this.deviceState[device.id]?.alias || device.alias || this.suggestName(device);
            const selection = this.playerSelections.get(device.id);
            const isChecked = selection?.checked ?? !device.id.includes('monitor');
            const volume = selection?.volume ?? 75;

            return `
                <div class="card mb-2">
                    <div class="card-body py-2">
                        <div class="form-check form-switch d-flex align-items-center">
                            <input class="form-check-input me-3" type="checkbox"
                                   id="create-player-${escapeHtml(device.id)}"
                                   ${isChecked ? 'checked' : ''}
                                   data-device-id="${escapeHtml(device.id)}"
                                   data-device-name="${escapeHtml(alias)}">
                            <div class="flex-grow-1 overflow-hidden">
                                <label class="form-check-label fw-bold" for="create-player-${escapeHtml(device.id)}">
                                    ${escapeHtml(alias)}
                                </label>
                                <small class="text-muted d-block text-truncate">${escapeHtml(device.id)}</small>
                            </div>
                            <div class="d-flex align-items-center">
                                <label class="me-2 text-muted small">${th('wizard.volume')}</label>
                                <input type="range" class="form-range wizard-volume-slider" aria-label="${th('common.volume_of', { name: alias })}"
                                       min="0" max="100" value="${volume}"
                                       id="volume-${escapeHtml(device.id)}"
                                       oninput="document.getElementById('volume-label-${escapeHtml(device.id)}').textContent = this.value + '%'">
                                <span class="ms-2 text-muted small wizard-volume-label" id="volume-label-${escapeHtml(device.id)}">${volume}%</span>
                            </div>
                        </div>
                    </div>
                </div>
            `;
        }).join('');

        const hiddenCount = this.devices.filter(d => this.deviceState[d.id]?.hidden || d.hidden).length;

        return `
            <div>
                <h4><i class="fas fa-play me-2"></i>${th('wizard.players_title')}</h4>
                <p class="text-muted">
                    ${th('wizard.players_text')}
                </p>

                <div id="playerCreationList">
                    ${playerHtml}
                </div>

                ${hiddenCount > 0 ? `
                    <div class="alert alert-secondary mt-3 mb-0">
                        <i class="fas fa-eye-slash me-2"></i>
                        ${th('wizard.players_hidden', { count: hiddenCount })}
                    </div>
                ` : `
                    <div class="alert alert-info mt-3 mb-0">
                        <i class="fas fa-info-circle me-2"></i>
                        ${th('wizard.players_note')}
                    </div>
                `}
            </div>
        `;
    },

    // Step 5: Complete
    renderComplete() {
        const deviceCount = this.devices.length;
        const aliasCount = Object.values(this.deviceState).filter(d => d.alias).length;
        const hiddenCount = this.devices.filter(d => this.deviceState[d.id]?.hidden || d.hidden).length;
        const sinkCount = this.customSinks.length;
        const playerCount = this.playersToCreate.filter(player => !this.createdDevices.has(player.device)).length;

        return `
            <div class="text-center py-4">
                <i class="fas fa-check-circle fa-4x text-success mb-4"></i>
                <h2>${th('wizard.done_title')}</h2>
                <p class="text-muted lead">
                    ${th('wizard.done_text')}
                </p>

                <div class="card mx-auto" style="max-width: 400px;">
                    <div class="card-body">
                        <h5 class="card-title">${th('wizard.summary')}</h5>
                        <ul class="list-unstyled text-start mb-0">
                            <li class="mb-2"><i class="fas fa-volume-up text-primary me-2"></i>${th('wizard.summary_devices', { count: deviceCount })}</li>
                            <li class="mb-2"><i class="fas fa-tag text-primary me-2"></i>${th('wizard.summary_named', { count: aliasCount })}</li>
                            ${hiddenCount > 0 ? `<li class="mb-2"><i class="fas fa-eye-slash text-secondary me-2"></i>${th('wizard.summary_hidden', { count: hiddenCount })}</li>` : ''}
                            <li class="mb-2"><i class="fas fa-layer-group text-primary me-2"></i>${th('wizard.summary_zones', { count: sinkCount })}</li>
                            <li><i class="fas fa-play text-primary me-2"></i><span id="wizardPendingPlayers">${th('wizard.summary_players', { count: playerCount })}</span></li>
                        </ul>
                    </div>
                </div>
                <div id="wizardCompletionError" class="alert alert-danger mt-3 text-start d-none" tabindex="-1" role="alert"></div>
            </div>
        `;
    },

    // Load devices from API and re-render the identify step
    async loadDevicesForIdentify() {
        try {
            const response = await fetch('./api/devices');
            const data = await response.json();
            this.devices = data.devices || [];

            // Initialize device state from API data
            this.devices.forEach(device => {
                if (!this.deviceState[device.id]) {
                    this.deviceState[device.id] = {
                        alias: device.alias || '',
                        hidden: device.hidden || false
                    };
                }
            });

            // Re-render the identify step with the loaded devices
            const content = document.getElementById('wizardContent');
            if (content && this.STEPS[this.currentStep].id === 'identify') {
                content.innerHTML = this.renderIdentify();
            }
        } catch (error) {
            console.error('Failed to load devices:', error);
            const container = document.getElementById('wizardIdentifyList');
            if (container) {
                container.innerHTML = `
                    <div class="alert alert-danger">
                        <i class="fas fa-exclamation-triangle me-2"></i>
                        ${th('wizard.devices_failed')}
                    </div>
                `;
            }
        }
    },

    // Refresh devices and re-render the identify step
    async refreshDevicesForIdentify() {
        const container = document.getElementById('wizardIdentifyList');
        if (container) {
            container.innerHTML = `
                <div class="text-center py-4">
                    <div class="spinner-border text-primary" role="status">
                        <span class="visually-hidden">${th('common.loading')}</span>
                    </div>
                    <p class="text-muted mt-2">${th('wizard.refreshing')}</p>
                </div>
            `;
        }

        try {
            await fetch('./api/devices/refresh', { method: 'POST' });
            this.devices = [];  // Clear to trigger reload
            await this.loadDevicesForIdentify();
        } catch (error) {
            console.error('Failed to refresh devices:', error);
        }
    },

    // Play test tone on device
    async playTestTone(deviceId) {
        const btn = document.getElementById(`tone-btn-${deviceId}`);
        if (!btn) return;

        const originalContent = btn.innerHTML;
        btn.innerHTML = '<i class="fas fa-spinner fa-spin me-1"></i>' + th('wizard.playing') + '';
        btn.disabled = true;
        btn.classList.add('playing');

        try {
            const response = await fetch(`./api/devices/${encodeURIComponent(deviceId)}/test-tone`, {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ frequencyHz: 1000, durationMs: 1500 })
            });

            if (!response.ok) {
                const error = await response.json();
                throw new Error(serverText(error.message) || t('common.tone_failed'));
            }
        } catch (error) {
            console.error('Failed to play test tone:', error);
            showAlert(t('common.tone_failed_because', { error: error.message }), 'danger');
        } finally {
            btn.innerHTML = originalContent;
            btn.disabled = false;
            btn.classList.remove('playing');
        }
    },

    // Play test tone on custom sink
    async playTestToneForSink(sinkName) {
        const btn = document.getElementById(`sink-tone-btn-${sinkName}`);
        if (!btn) return;

        const originalContent = btn.innerHTML;
        btn.innerHTML = '<i class="fas fa-spinner fa-spin"></i>';
        btn.disabled = true;

        try {
            const response = await fetch(`./api/sinks/${encodeURIComponent(sinkName)}/test-tone`, {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ frequencyHz: 1000, durationMs: 1500 })
            });

            if (!response.ok) {
                const error = await response.json();
                throw new Error(serverText(error.message) || t('common.tone_failed'));
            }
        } catch (error) {
            console.error('Failed to play test tone for sink:', error);
            showAlert(t('common.tone_failed_because', { error: error.message }), 'danger');
        } finally {
            btn.innerHTML = originalContent;
            btn.disabled = false;
        }
    },

    // Play test tone for a specific channel in wizard remap sink
    async playRemapChannelTestTone(channel) {
        const masterSelect = document.getElementById('wizardRemapMaster');
        let channelSelect, btn;
        if (channel === 'mono') {
            channelSelect = document.getElementById('wizardRemapMono');
            btn = document.getElementById('wizardRemapMonoTestBtn');
        } else {
            channelSelect = document.getElementById(channel === 'left' ? 'wizardRemapLeft' : 'wizardRemapRight');
            btn = document.getElementById(channel === 'left' ? 'wizardRemapLeftTestBtn' : 'wizardRemapRightTestBtn');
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
            console.error('Failed to play channel test tone:', error);
            showAlert(t('common.tone_failed_because', { error: error.message }), 'danger');
        } finally {
            btn.innerHTML = originalContent;
            btn.disabled = false;
            btn.classList.remove('playing');
        }
    },

    // Toggle device hidden state
    async toggleHidden(deviceId) {
        if (!this.deviceState[deviceId]) {
            this.deviceState[deviceId] = { alias: '', hidden: false };
        }
        const newHidden = !this.deviceState[deviceId].hidden;
        this.deviceState[deviceId].hidden = newHidden;

        // Persist to server
        try {
            await fetch(`./api/devices/${encodeURIComponent(deviceId)}/hidden`, {
                method: 'PUT',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ hidden: newHidden })
            });
        } catch (error) {
            console.error('Failed to save hidden state:', error);
        }

        // Re-render identify step to update UI
        if (this.STEPS[this.currentStep].id === 'identify') {
            const content = document.getElementById('wizardContent');
            if (content) {
                content.innerHTML = this.renderIdentify();
            }
        }
    },

    // Set device alias - persists immediately to API
    async setAlias(deviceId, alias) {
        if (!this.deviceState[deviceId]) {
            this.deviceState[deviceId] = { alias: '', hidden: false };
        }
        this.deviceState[deviceId].alias = alias;

        // Persist to server immediately (same pattern as toggleHidden)
        try {
            await fetch(`./api/devices/${encodeURIComponent(deviceId)}/alias`, {
                method: 'PUT',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ alias: alias })
            });
        } catch (error) {
            console.error(`Failed to save alias for ${deviceId}:`, error);
        }
    },

    // Handle Enter key in alias input - save and exit edit mode
    handleAliasKeydown(event, deviceId, input) {
        if (event.key === 'Enter') {
            event.preventDefault();
            this.setAlias(deviceId, input.value);
            input.blur();
        }
    },

    // Suggest a name for a device
    suggestName(device) {
        // Use alias if available (already user-provided, assume valid)
        if (device.alias) return sanitizePlayerName(device.alias);

        // Try to create a friendly name from the device name
        let name = device.name || device.id;

        // Remove common prefixes/suffixes
        name = name.replace(/^alsa_output\./, '');
        name = name.replace(/\.analog-stereo$/, '');
        name = name.replace(/\.iec958-stereo$/, '');
        name = name.replace(/usb-|pci-/gi, '');

        // Capitalize first letter of each word
        name = name.split(/[-_.]/).map(word =>
            word.charAt(0).toUpperCase() + word.slice(1).toLowerCase()
        ).join(' ');

        // Sanitize to remove invalid characters (like parentheses)
        // and limit length for player name compatibility
        return sanitizePlayerName(name);
    },

    // Save aliases to server
    async saveAliases() {
        for (const [deviceId, data] of Object.entries(this.deviceState)) {
            if (data.alias) {
                try {
                    await fetch(`./api/devices/${encodeURIComponent(deviceId)}/alias`, {
                        method: 'PUT',
                        headers: { 'Content-Type': 'application/json' },
                        body: JSON.stringify({ alias: data.alias })
                    });
                } catch (error) {
                    console.error(`Failed to save alias for ${deviceId}:`, error);
                }
            }
        }
    },

    // Collect players to create from form
    collectPlayersToCreate() {
        this.playersToCreate = [];
        const checkboxes = document.querySelectorAll('#wizardContent [id^="create-player-"]');

        checkboxes.forEach(checkbox => {
            const deviceId = checkbox.dataset.deviceId;
            const deviceName = checkbox.dataset.deviceName;
            const volumeInput = document.getElementById(`volume-${deviceId}`);
            const volume = volumeInput ? parseInt(volumeInput.value) : 75;
            this.playerSelections.set(deviceId, { checked: checkbox.checked, volume });
            if (!checkbox.checked) return;

            // Sanitize the player name to ensure it's valid
            // (removes parentheses and other invalid characters)
            const sanitizedName = sanitizePlayerName(deviceName);

            // Skip if sanitized name is empty (unlikely but possible)
            if (!sanitizedName) {
                console.warn(`Skipping player with invalid name from device: ${deviceId}`);
                return;
            }

            this.playersToCreate.push({
                name: sanitizedName,
                device: deviceId,
                volume: volume,
                autostart: true
            });
        });
    },

    // Load configured relay boards for the triggers step.
    async loadTriggerBoards() {
        try {
            const response = await fetch('./api/triggers');
            if (!response.ok) { this.triggerBoards = []; return; }
            const data = await response.json();
            this.triggerBoards = data.boards || [];
            this.triggersEnabled = !!data.enabled;
        } catch (error) {
            console.error('Failed to load trigger boards:', error);
            this.triggerBoards = [];
        }
    },

    // Step: assign zones/sinks to relay channels using the shared chip picker.
    renderTriggers() {
        // Route chip-picker callbacks to wizard-scoped handlers for this step.
        window.addTriggerSink = (b, c, s) => this.wizardAddTriggerSink(b, c, s);
        window.removeTriggerSink = (b, c, s) => this.wizardRemoveTriggerSink(b, c, s);

        const sinkList = this.customSinks.map(s => ({ name: s.name, description: s.description || s.name }));
        const boardsHtml = this.triggerBoards.map(board => {
            const rows = (board.triggers || []).map(trigger => `
                <tr>
                    <td><span class="badge bg-primary">${th('relays.channel', { number: parseInt(trigger.channel, 10) })}</span></td>
                    <td>
                        <div id="wizard-trigger-sink-${board.boardId.replace(/[^a-zA-Z0-9]/g, '_')}-${trigger.channel}">
                            ${renderSinkChips(board.boardId, trigger.channel, trigger.customSinkNames, sinkList, false)}
                        </div>
                    </td>
                </tr>`).join('');
            return `
                <h6 class="mt-3">${escapeHtml(board.displayName || board.boardId)}</h6>
                <table class="table table-sm align-middle">
                    <thead><tr><th style="width:6rem">${th('relays.channel_heading')}</th><th>${th('wizard.zones_heading')}</th></tr></thead>
                    <tbody>${rows}</tbody>
                </table>`;
        }).join('');

        return `
            <div class="py-2">
                <h4>${th('wizard.relays_title')}</h4>
                <p class="text-muted">${th('wizard.relays_text')}</p>
                ${boardsHtml}
            </div>`;
    },

    wizardGetTrigger(boardId, channel) {
        const board = this.triggerBoards.find(b => b.boardId === boardId);
        return board?.triggers?.find(trigger => trigger.channel === channel);
    },

    async wizardAddTriggerSink(boardId, channel, sinkName) {
        if (!sinkName) return;
        const trigger = this.wizardGetTrigger(boardId, channel);
        if (!trigger) return;
        trigger.customSinkNames = trigger.customSinkNames || [];
        if (!trigger.customSinkNames.includes(sinkName)) trigger.customSinkNames.push(sinkName);
        await this.wizardSaveTriggerSinks(boardId, channel);
    },

    async wizardRemoveTriggerSink(boardId, channel, sinkName) {
        const trigger = this.wizardGetTrigger(boardId, channel);
        if (!trigger) return;
        trigger.customSinkNames = (trigger.customSinkNames || []).filter(n => n !== sinkName);
        await this.wizardSaveTriggerSinks(boardId, channel);
    },

    async wizardSaveTriggerSinks(boardId, channel) {
        const trigger = this.wizardGetTrigger(boardId, channel);
        const names = trigger ? (trigger.customSinkNames || []) : [];

        try {
            // Ensure the feature is enabled before the first assignment.
            if (!this.triggersEnabled) {
                await fetch('./api/triggers/enabled', {
                    method: 'PUT', headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({ enabled: true })
                });
                this.triggersEnabled = true;
            }
            const url = boardId.includes('/')
                ? `./api/triggers/boards/channel?boardId=${encodeURIComponent(boardId)}&channel=${channel}`
                : `./api/triggers/boards/${encodeURIComponent(boardId)}/${channel}`;
            const response = await fetch(url, {
                method: 'PUT', headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ channel, customSinkNames: names })
            });
            if (!response.ok) {
                const error = await response.json();
                throw new Error(serverText(error.message) || t('relays.update_failed'));
            }
            const safe = boardId.replace(/[^a-zA-Z0-9]/g, '_');
            const container = document.getElementById(`wizard-trigger-sink-${safe}-${channel}`);
            const sinkList = this.customSinks.map(s => ({ name: s.name, description: s.description || s.name }));
            if (container) container.innerHTML = renderSinkChips(boardId, channel, names, sinkList, false);
            showAlert(t('relays.updated'), 'success', 2000);
        } catch (error) {
            console.error('Failed to save trigger assignment:', error);
            showAlert(t('relays.update_failed_because', { error: error.message }), 'danger');
        }
    },

    // Complete the wizard
    async complete() {
        if (this.finishing) return;
        this.finishing = true;
        const finishButton = document.getElementById('wizardNext');
        const backButton = document.getElementById('wizardPrev');
        const errorBox = document.getElementById('wizardCompletionError');
        finishButton.disabled = backButton.disabled = true;
        errorBox.classList.add('d-none');
        const showError = (message, failed = []) => {
            errorBox.textContent = message;
            if (failed.length) {
                const list = document.createElement('ul');
                for (const { name, error } of failed) {
                    const item = document.createElement('li');
                    item.textContent = t('wizard.player_failure', { name, error });
                    list.appendChild(item);
                }
                errorBox.appendChild(list);
            }
            errorBox.classList.remove('d-none');
            errorBox.focus();
        };
        try {
            const pending = this.playersToCreate.filter(player => !this.createdDevices.has(player.device));
            if (pending.length > 0) {
                const players = pending.map(player => {
                    const key = JSON.stringify(player);
                    if (!this.playerCreationRequests.has(key)) {
                        this.playerCreationRequests.set(key, Array.from(crypto.getRandomValues(new Uint32Array(4))));
                    }
                    return { ...player, requestId: this.playerCreationRequests.get(key) };
                });
                const response = await fetch('./api/onboarding/create-players', {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({ players })
                });
                if (!response.ok) throw new Error(t('wizard.failed'));
                const result = await response.json();
                for (const index of result.createdIndices) {
                    this.createdDevices.add(pending[index].device);
                }
                document.getElementById('wizardPendingPlayers').textContent = t('wizard.summary_players', {
                    count: pending.length - result.createdIndices.length
                });
                if (!result.success) {
                    showError(t('wizard.players_failed', { count: this.createdDevices.size }), result.failed);
                    return;
                }
            }

            const response = await fetch('./api/onboarding/complete', {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({
                    devicesConfigured: Object.keys(this.deviceState).length,
                    playersCreated: this.createdDevices.size
                })
            });
            if (!response.ok) throw new Error(t('wizard.failed'));

            this.hide();

            // Refresh the main page
            if (typeof refreshStatus === 'function') {
                await refreshStatus();
            }
            if (typeof refreshDevices === 'function') {
                await refreshDevices();
            }

            showAlert(t('wizard.completed', { count: this.createdDevices.size }), 'success');
        } catch (error) {
            console.error('Failed to complete onboarding:', error);
            showError(t('wizard.failed'));
        } finally {
            this.finishing = false;
            finishButton.disabled = backButton.disabled = false;
        }
    }
};

// Initialize wizard when DOM is ready
document.addEventListener('DOMContentLoaded', async () => {
    await textsReady;
    Wizard.init();
});

// Export as OnboardingWizard for app.js integration
const OnboardingWizard = {
    start: () => Wizard.show(),
    skip: () => Wizard.skip(),
    isActive: () => Wizard.modal && Wizard.modal._isShown
};
