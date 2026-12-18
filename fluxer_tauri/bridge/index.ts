// SPDX-License-Identifier: AGPL-3.0-or-later
// Tauri 2.x initialization script providing the `window.electron` bridge expected by `fluxer_app`.

import {Channel, invoke} from '@tauri-apps/api/core';
import {listen, type UnlistenFn} from '@tauri-apps/api/event';

type Unsubscribe = () => void;

function noopUnsubscribe(): Unsubscribe {
	return () => {};
}

function subscribeTauriEvent<T>(eventName: string, callback: (payload: T) => void): Unsubscribe {
	let disposed = false;
	let unlisten: UnlistenFn | null = null;

	void listen<T>(eventName, (event) => {
		if (!disposed) {
			callback(event.payload);
		}
	}).then((fn) => {
		if (disposed) {
			fn();
		} else {
			unlisten = fn;
		}
	});

	return () => {
		disposed = true;
		if (unlisten) {
			unlisten();
			unlisten = null;
		}
	};
}

function detectPlatform(): 'win32' | 'darwin' | 'linux' {
	const ua = navigator.userAgent.toLowerCase();
	if (ua.includes('windows')) return 'win32';
	if (ua.includes('mac os') || ua.includes('macintosh')) return 'darwin';
	return 'linux';
}

const platform = detectPlatform();

const authTokensByOrigin = new Map<string, string>();
let lastKnownAuthToken: string | null = null;
const capturedLocalStorage: Storage | null = (() => {
	try {
		return typeof window !== 'undefined' ? window.localStorage : null;
	} catch {
		return null;
	}
})();
const displayMediaListeners = new Set<
	(requestId: string, info: {audioRequested: boolean; videoRequested: boolean; supportsLoopbackAudio: boolean}) => void
>();
const pendingDisplayMediaSelections = new Map<
	string,
	{resolve: (res: {sourceId: string | null; withAudio: boolean}) => void}
>();
let displayMediaReqSeq = 0;

function setAuthTokenForEndpoint(endpoint: string | null | undefined, token: string | null | undefined): void {
	if (!token) return;
	lastKnownAuthToken = token;
	if (!endpoint) return;
	try {
		authTokensByOrigin.set(new URL(endpoint).origin, token);
	} catch {
		// ignore invalid URL
	}
}

function cacheAccountRecordToken(account: {record?: Record<string, unknown>} | null | undefined): void {
	if (!account?.record) return;
	const token = typeof account.record.token === 'string' ? account.record.token : null;
	const instance = account.record.instance as {apiEndpoint?: unknown; webAppEndpoint?: unknown} | undefined;
	const apiEndpoint = typeof instance?.apiEndpoint === 'string' ? instance.apiEndpoint : null;
	const webAppEndpoint = typeof instance?.webAppEndpoint === 'string' ? instance.webAppEndpoint : null;
	setAuthTokenForEndpoint(apiEndpoint, token);
	setAuthTokenForEndpoint(webAppEndpoint, token);
}

function parseTokenValue(raw: string | null | undefined): string | null {
	if (typeof raw !== 'string' || raw.length === 0) return null;
	const trimmed = raw.trim();
	if (!trimmed || trimmed === 'null' || trimmed === 'undefined') return null;
	if (trimmed.startsWith('"') && trimmed.endsWith('"')) {
		try {
			const parsed = JSON.parse(trimmed);
			return typeof parsed === 'string' && parsed.length > 0 ? parsed : null;
		} catch {
			return null;
		}
	}
	return trimmed;
}

function cacheStorageToken(key: string, value: string | null | undefined): void {
	if (key !== 'token' && key !== 'auth_token') return;
	const parsed = parseTokenValue(value);
	if (parsed) {
		lastKnownAuthToken = parsed;
	}
}

function resolveFallbackToken(): string | null {
	if (lastKnownAuthToken) return lastKnownAuthToken;
	try {
		const storage = capturedLocalStorage ?? (typeof localStorage !== 'undefined' ? localStorage : null);
		const fromLocal = parseTokenValue(storage?.getItem('token'));
		if (fromLocal) {
			lastKnownAuthToken = fromLocal;
			return fromLocal;
		}
	} catch {
		// ignore storage access errors
	}
	return null;
}

const defaultWindowBehavior = {
	minimizeToTray: true,
	closeToTray: true,
	startMinimized: false,
	hardwareAcceleration: true,
};

const defaultTroubleshooting = {
	disableHardwareAcceleration: false,
	disableModuleUpdates: false,
};

const defaultSpellcheckState = {
	enabled: true,
	engine: 'web',
	autoDetect: true,
	languages: [navigator.language || 'en-US'],
	personalDictionary: [] as string[],
};

type UpdaterContext = 'user' | 'background' | 'focus';

type UpdaterEvent =
	| {type: 'checking'; context: UpdaterContext}
	| {type: 'available'; context: UpdaterContext; version?: string | null; downloadUrl?: string; sha256?: string | null}
	| {type: 'not-available'; context: UpdaterContext}
	| {type: 'error'; context: UpdaterContext; message: string};

interface UpdateCheckResult {
	currentVersion: string;
	latestVersion: string | null;
	channel: 'stable' | 'dev';
	isPrerelease: boolean;
	updateAvailable: boolean;
	canSelfUpdate: boolean;
	portable: boolean;
	releaseUrl: string | null;
	downloadUrl: string | null;
	assetName: string | null;
	sha256: string | null;
	releaseNotes: string | null;
}

interface DesktopUpdateStatePayload {
	available: boolean;
	updating: boolean;
	replacesShell: boolean;
	version?: string | null;
	channel?: string;
}

const updaterListeners = new Set<(event: UpdaterEvent) => void>();

function emitUpdaterEvent(event: UpdaterEvent): void {
	for (const cb of updaterListeners) {
		try {
			cb(event);
		} catch {
			// ignore listener errors
		}
	}
}

const api = {
	platform,
	buildChannel: 'stable' as const,
	localDevelopmentInstanceUrl: null,
	offlineBuild: false,

	getDesktopInfo: () => invoke('get_desktop_info'),
	getAppVersion: () => invoke<string>('get_current_version'),
	getUpdateChannel: () => invoke<'stable' | 'dev'>('get_update_channel'),
	setUpdateChannel: (channel: 'stable' | 'dev') => invoke<'stable' | 'dev'>('set_update_channel', {channel}),
	onUpdateChannelChanged: (callback: (channel: 'stable' | 'dev') => void): Unsubscribe =>
		subscribeTauriEvent<'stable' | 'dev'>('fluxer://updater-channel-changed', callback),
	checkForUpdates: (force = true, channel?: 'stable' | 'dev') =>
		invoke<UpdateCheckResult>('check_for_updates', {force, channel: channel ?? null}),
	getGpuInfo: async () => ({auxAttributes: {}, featureStatus: {}, gpuDevice: [], devices: []}),

	getDesktopWindowBehaviorSettings: async () => ({...defaultWindowBehavior}),
	setDesktopWindowBehaviorSettings: async (settings: Record<string, unknown>) => ({
		...defaultWindowBehavior,
		...settings,
	}),
	getDesktopWindowBehaviorPendingRestart: async () => false,
	desktopAppRelaunch: () => invoke<void>('desktop_app_relaunch'),

	// Theme local files (stubs until Tauri dialog/fs integration is wired)
	pickThemeLocalFiles: async () => [],
	readThemeLocalFiles: async () => [],
	clearThemeLocalFiles: async () => {},
	importThemeDirectory: async () => [],
	pickThemeLinkedFiles: async () => [],
	watchThemeLinkedFiles: async () => {},
	onThemeLinkedFileChange: noopUnsubscribe,
	importThemeFolder: async () => null,
	watchThemeFolders: async () => {},
	removeThemeFolder: async () => {},
	onThemeFolderChange: noopUnsubscribe,
	themeFolderWatch: true as const,

	// Voice background media cache
	cacheVoiceBackgroundMedia: async () => ({ok: false}),
	readVoiceBackgroundMedia: async () => null,
	deleteVoiceBackgroundMedia: async () => {},

	favoritesCopies: {
		getStatus: async () => ({available: false, copying: false}),
		copy: async () => ({ok: false}),
		onStatus: noopUnsubscribe,
	},

	getDesktopTroubleshootingSettings: async () => ({...defaultTroubleshooting}),
	setDesktopDisableHardwareAcceleration: async (opts: {disabled?: boolean}) => ({
		...defaultTroubleshooting,
		disableHardwareAcceleration: Boolean(opts?.disabled),
	}),
	setDesktopDisableModuleUpdates: async (opts: {disabled?: boolean}) => ({
		...defaultTroubleshooting,
		disableModuleUpdates: Boolean(opts?.disabled),
	}),

	onUpdaterEvent: (callback: (event: UpdaterEvent) => void): Unsubscribe => {
		updaterListeners.add(callback);
		return () => {
			updaterListeners.delete(callback);
		};
	},
	updaterCheck: async (context: UpdaterContext = 'background') => {
		emitUpdaterEvent({type: 'checking', context});
		try {
			const result = await invoke<UpdateCheckResult>('check_for_updates', {
				force: context === 'user',
			});
			if (result.updateAvailable && !result.canSelfUpdate) {
				emitUpdaterEvent({
					type: 'available',
					context,
					version: result.latestVersion,
					downloadUrl: result.downloadUrl ?? result.releaseUrl ?? undefined,
					sha256: result.sha256 ?? null,
				});
			} else {
				// When canSelfUpdate is true, desktopUpdate state triggers the native 1-click "Update now" flow
				emitUpdaterEvent({type: 'not-available', context});
			}
		} catch (error) {
			emitUpdaterEvent({
				type: 'error',
				context,
				message: error instanceof Error ? error.message : String(error),
			});
		}
	},

	// Window controls
	windowMinimize: () => {
		void invoke('window_minimize');
	},
	windowMaximize: () => {
		void invoke('window_maximize');
	},
	windowClose: () => {
		void invoke('window_close');
	},
	windowIsMaximized: () => invoke<boolean>('window_is_maximized'),
	windowIsShown: () => invoke<boolean>('window_is_shown'),
	onWindowShownChange: (callback: (shown: boolean) => void) =>
		subscribeTauriEvent<boolean>('fluxer://window-shown-change', callback),
	onWindowLiveResizeChange: noopUnsubscribe,
	onWindowMaximizeChange: (callback: (maximized: boolean) => void) =>
		subscribeTauriEvent<boolean>('fluxer://window-maximize-change', callback),

	// Downloads
	onDownloadsChanged: noopUnsubscribe,
	downloadsList: async () => [],
	downloadCancel: () => {},
	downloadOpen: () => {},
	downloadReveal: () => {},
	downloadDismiss: () => {},
	downloadsClear: () => {},
	downloadFile: async () => ({success: false, error: 'Use external browser download'}),

	// Popouts
	popoutSetAlwaysOnTop: async () => false,
	popoutFocus: async () => false,
	cssEditorWindow: true as const,
	openVoiceDebugEventSinkPopout: async () => {},
	appendVoiceDebugEventSinkEntries: () => {},
	setVoiceDebugEventSinkStatsHtml: () => {},

	// External & clipboard
	openExternal: (url: string) => invoke<void>('open_external', {url}),
	clipboardWriteText: (text: string) => navigator.clipboard.writeText(text),
	clipboardReadText: () => navigator.clipboard.readText(),
	clipboardWriteFile: async () => ({ok: false}),
	pasteFromClipboard: async () => {},

	// Deep links
	onDeepLink: noopUnsubscribe,
	getInitialDeepLink: async () => null,

	// Autostart
	autostartEnable: async () => {},
	autostartDisable: async () => {},
	autostartIsEnabled: async () => false,
	autostartIsInitialized: async () => true,
	autostartMarkInitialized: async () => {},

	// Linux app menu
	linuxAppMenuEntryGet: async () => ({supported: false, enabled: false, promptDismissed: true}),
	linuxAppMenuEntrySet: async () => ({supported: false, enabled: false, promptDismissed: true}),
	linuxAppMenuEntryDismissPrompt: async () => {},

	// Permissions
	checkMediaAccess: async () => 'granted',
	requestMediaAccess: async () => true,
	openMediaAccessSettings: async () => {},
	openInputMonitoringSettings: async () => {},
	getInputMonitoringPermissionStatus: async () => 'granted',
	requestInputMonitoringPermission: async () => 'granted',
	getScreenRecordingPermissionStatus: async () => 'granted',
	requestScreenRecordingPermission: async () => 'granted',

	// Notifications & badges
	showNotification: async (options: {title?: string; body?: string}) => {
		if ('Notification' in window && Notification.permission === 'granted') {
			new Notification(options.title ?? 'Fluxer', {body: options.body});
		}
		return {shown: true};
	},
	shouldPlayNotificationSound: async () => true,
	getStreamerModeCaptureAppStatus: async () => ({active: false}),
	closeNotification: () => {},
	closeNotifications: () => {},
	onNotificationClick: noopUnsubscribe,
	setBadgeCount: () => {},
	setUnreadBadge: () => {},
	setNativeLocale: (locale: string, strings: Record<string, string>) => {
		void invoke('set_native_locale', {locale, strings});
	},
	flashFrame: (persistent?: boolean) => {
		void invoke('flash_frame', {persistent: Boolean(persistent)});
	},
	stopFlashFrame: () => {
		void invoke('stop_flash_frame');
	},
	setTaskbarProgress: () => {},
	onJumpListNewDm: noopUnsubscribe,

	// Zoom & accessibility
	setZoomFactor: (factor: number) => {
		void invoke('set_zoom_factor', {factor});
	},
	getAccessibilitySupportEnabled: async () => false,
	getSystemLocale: () => invoke<string>('get_system_locale'),
	onAccessibilitySupportChanged: noopUnsubscribe,
	getLinuxAppearance: async () => ({colorScheme: 'no-preference', reducedMotion: false}),
	setPrebootTheme: () => {},
	onLinuxAppearanceChanged: noopUnsubscribe,
	onZoomIn: noopUnsubscribe,
	onZoomOut: noopUnsubscribe,
	onZoomReset: noopUnsubscribe,
	onOpenSettings: (callback: () => void) => subscribeTauriEvent<void>('fluxer://open-settings', callback),

	// Tray & streaming
	setTrayRuntimeState: (state: Record<string, unknown>) => {
		void invoke('set_tray_runtime_state', {state});
	},
	setDirectMessagesAvailable: () => {},
	acquireStreamingPriority: () => {},
	releaseStreamingPriority: () => {},
	getStreamingPriorityDiagnostics: async () => ({supported: false, active: false}),
	onTrayAction: (callback: (action: unknown) => void) =>
		subscribeTauriEvent<unknown>('fluxer://tray-action', callback),

	// Global key hooks & shortcuts
	globalKeyHookStart: async () => false,
	globalKeyHookStop: async () => {},
	checkInputMonitoringAccess: async () => false,
	globalKeyHookRegister: async () => {},
	globalKeyHookUnregister: async () => {},
	globalKeyHookUnregisterAll: async () => {},
	linuxEvdevStatus: async () => ({
		supported: false,
		hasAccess: false,
		canPrompt: false,
		sandboxed: false,
		username: null,
		totalEventDevices: 0,
		readableEventDevices: 0,
		inInputGroup: false,
	}),
	onGlobalKeyEvent: noopUnsubscribe,
	onGlobalMouseEvent: noopUnsubscribe,
	onGlobalKeybindTriggered: noopUnsubscribe,
	globalShortcuts: {
		sync: async () => {},
		setPaused: async () => {},
		getStatus: async () => ({
			backend: 'none',
			platform: platform === 'win32' ? 'windows' : platform === 'darwin' ? 'macos' : 'linux',
			linux: null,
			hooksActive: false,
			hookError: null,
			supportsMouseButtons: false,
			supportsModifierOnly: false,
		}),
		onStatus: noopUnsubscribe,
		onEvent: noopUnsubscribe,
		setUp: async () => ({
			backend: 'none',
			platform: platform === 'win32' ? 'windows' : platform === 'darwin' ? 'macos' : 'linux',
			linux: null,
			hooksActive: false,
			hookError: null,
			supportsMouseButtons: false,
			supportsModifierOnly: false,
		}),
		recheck: async () => ({
			backend: 'none',
			platform: platform === 'win32' ? 'windows' : platform === 'darwin' ? 'macos' : 'linux',
			linux: null,
			hooksActive: false,
			hookError: null,
			supportsMouseButtons: false,
			supportsModifierOnly: false,
		}),
		configure: async () => {},
		setDirectInputEnabled: async () => ({
			backend: 'none',
			platform: platform === 'win32' ? 'windows' : platform === 'darwin' ? 'macos' : 'linux',
			linux: null,
			hooksActive: false,
			hookError: null,
			supportsMouseButtons: false,
			supportsModifierOnly: false,
		}),
		startCapture: async () => null,
		stopCapture: async () => {},
		onCapture: noopUnsubscribe,
	},

	// Spellcheck
	spellcheckSetState: async (state: Record<string, unknown>) => ({...defaultSpellcheckState, ...state}),
	spellcheckGetAvailableLanguages: async () => [navigator.language || 'en-US'],
	spellcheckGetBundledDictionaries: async () => [],
	onSpellcheckStateChanged: noopUnsubscribe,
	onSpellcheckEngineResolved: noopUnsubscribe,
	onTextareaContextMenu: noopUnsubscribe,
	spellcheckReplaceMisspelling: async () => {},
	spellcheckAddWordToDictionary: async () => {},

	// Passkeys (delegate to WebAuthn in WebView2 where available)
	passkeyIsSupported: async () => typeof PublicKeyCredential !== 'undefined',
	passkeySupportsPhone: async () => false,
	passkeyAuthenticate: async () => {
		throw new Error('Use browser WebAuthn directly');
	},
	passkeyRegister: async () => {
		throw new Error('Use browser WebAuthn directly');
	},

	// Native media stubs (browser WebRTC / getDisplayMedia used as fallback)
	virtmic: {
		getAvailability: async () => ({available: false}),
		listTargets: async () => ({ok: false, targets: [], availability: {available: false}}),
		stop: async () => {},
	},
	nativeAudio: (() => {
		type NativeAudioFrame = {
			captureId: string;
			sampleRate: number;
			channels: number;
			timestampUs: number;
			samples: ArrayBuffer;
		};
		const frameListeners = new Set<(frame: NativeAudioFrame) => void>();
		return {
			getAvailability: () => invoke('native_audio_get_availability'),
			listAudibleApplications: async () => [],
			resolveAudioRootPidForSource: (sourceId: string) =>
				invoke<number | null>('native_audio_resolve_pid', {sourceId}),
			start: async (options?: Record<string, unknown>) => {
				const channel = new Channel<ArrayBuffer | Uint8Array>();
				let activeCaptureId = '';
				let activeSampleRate = 48000;
				let activeChannels = 2;
				channel.onmessage = (raw: ArrayBuffer | Uint8Array) => {
					const bytes =
						raw instanceof Uint8Array
							? raw
							: raw instanceof ArrayBuffer
								? new Uint8Array(raw)
								: ArrayBuffer.isView(raw)
									? new Uint8Array(raw.buffer, raw.byteOffset, raw.byteLength)
									: null;
					if (!bytes || bytes.byteLength <= 8 || !activeCaptureId) return;
					const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
					const tsUs = Number(view.getBigUint64(0, true));
					const samples = bytes.slice(8).buffer;
					for (const cb of frameListeners) {
						try {
							cb({
								captureId: activeCaptureId,
								sampleRate: activeSampleRate,
								channels: activeChannels,
								timestampUs: tsUs,
								samples,
							});
						} catch {
							// ignore listener errors
						}
					}
				};
				const res = await invoke<{captureId: string; sampleRate: number; channels: number}>(
					'native_audio_start',
					{
						options: options ?? {},
						onFrame: channel,
					},
				);
				activeCaptureId = res.captureId;
				activeSampleRate = res.sampleRate;
				activeChannels = res.channels;
				return res;
			},
			setRule: async () => false,
			listPlaybackDevices: async () => [],
			setWinEndpoints: async () => false,
			stop: (captureId?: string) => invoke('native_audio_stop', {captureId: captureId ?? null}),
			onFrame: (cb: (frame: NativeAudioFrame) => void): Unsubscribe => {
				frameListeners.add(cb);
				return () => {
					frameListeners.delete(cb);
				};
			},
			onEnd: (cb: (payload: unknown) => void): Unsubscribe => subscribeTauriEvent('native-audio-end', cb),
		};
	})(),
	nativeScreenCapture: {
		onLifecycleEvent: noopUnsubscribe,
	},
	voiceEngine: {
		isAvailable: async () => false,
	},
	getDesktopSources: (types: Array<'screen' | 'window'>, _requestId?: string, options?: {listOnly?: boolean}) =>
		invoke('get_desktop_sources', {types, options}),
	getSystemIdleTimeMs: async () => 0,
	onDisplayMediaRequested: (
		callback: (
			requestId: string,
			info: {audioRequested: boolean; videoRequested: boolean; supportsLoopbackAudio: boolean},
		) => void,
	) => {
		displayMediaListeners.add(callback);
		return () => {
			displayMediaListeners.delete(callback);
		};
	},
	selectDisplayMediaSource: (requestId: string, sourceId: string | null, withAudio: boolean) => {
		const pending = pendingDisplayMediaSelections.get(requestId);
		if (pending) {
			pendingDisplayMediaSelections.delete(requestId);
			pending.resolve({sourceId, withAudio});
		}
	},
	setDisplayMediaPortalPreference: async () => {},

	capabilities: {
		appStore: true,
		gatewaySocket: false,
		youtubeNoCookie: true,
	},
	desktopKnownInstances: {
		getAll: () => invoke<Array<{instanceKey: string; domain: string; displayName: string; lastUsed: number}>>('store_known_instances_get_all'),
		upsert: (instance: {instanceKey: string; domain: string; displayName: string; lastUsed: number}) =>
			invoke<void>('store_known_instances_upsert', {instance}),
		delete: (instanceKey: string) => invoke<void>('store_known_instances_delete', {instanceKey}),
	},
	desktopAccounts: {
		getAll: async () => {
			const list = await invoke<Array<{storageKey: string; record: Record<string, unknown>}>>('store_accounts_get_all');
			for (const acc of list) cacheAccountRecordToken(acc);
			return list;
		},
		get: async (storageKey: string) => {
			const acc = await invoke<{storageKey: string; record: Record<string, unknown>} | null>('store_accounts_get', {storageKey});
			cacheAccountRecordToken(acc);
			return acc;
		},
		upsert: (account: {storageKey: string; record: Record<string, unknown>}) => {
			cacheAccountRecordToken(account);
			return invoke<void>('store_accounts_upsert', {account});
		},
		compareAndSwap: async (req: {
			expected: {storageKey: string; record: Record<string, unknown>};
			replacement: {storageKey: string; record: Record<string, unknown>};
		}) => {
			cacheAccountRecordToken(req.replacement);
			await invoke<void>('store_accounts_upsert', {account: req.replacement});
			return true;
		},
		delete: (storageKey: string) => invoke<void>('store_accounts_delete', {storageKey}),
		import: async (req: {records: ReadonlyArray<{storageKey: string; record: Record<string, unknown>}>}) => {
			for (const account of req.records) {
				await invoke<void>('store_accounts_upsert', {account});
			}
			return {imported: req.records.length, skipped: [], unusableInstances: []};
		},
		prune: async () => ({pruned: [], refusedReason: null}),
	},
	desktopStorage: {
		getStatus: async () => ({
			available: true,
			authorityExpected: true,
			schemaVersion: 1,
			quarantined: false,
			quarantineReason: null,
			unavailableReason: null,
		}),
		load: async (scope: string) => {
			const entries = await invoke<Array<{key: string; value: string; updatedAt: number}>>('store_storage_load', {
				scope,
			});
			for (const entry of entries) cacheStorageToken(entry.key, entry.value);
			return entries;
		},
		get: async (scope: string, key: string) => {
			const entry = await invoke<{key: string; value: string; updatedAt: number} | null>('store_storage_get', {
				scope,
				key,
			});
			if (entry) cacheStorageToken(entry.key, entry.value);
			return entry;
		},
		set: (scope: string, key: string, value: string) => {
			cacheStorageToken(key, value);
			return invoke<void>('store_storage_set', {scope, key, value});
		},
		delete: (scope: string, key: string) => invoke<void>('store_storage_delete', {scope, key}),
		clearAllForScope: (scope: string) => invoke<void>('store_storage_clear_scope', {scope}),
		clearAllExcept: async () => {},
		setMany: (writes: ReadonlyArray<{scope: string; key: string; value: string; ifAbsent?: boolean}>) => {
			for (const w of writes) cacheStorageToken(w.key, w.value);
			return invoke<void>('store_storage_set_many', {writes});
		},
		import: async (req: {entries: ReadonlyArray<{scope: string; key: string; value: string; updatedAt: number}>}) => {
			for (const entry of req.entries) cacheStorageToken(entry.key, entry.value);
			await invoke<void>('store_storage_set_many', {writes: req.entries});
			return {imported: req.entries.length, skipped: []};
		},
		getMarker: (key: string) => invoke<string | null>('store_storage_get_marker', {key}),
		setMarker: (key: string, value: string) => invoke<void>('store_storage_set_marker', {key, value}),
	},
	desktopModules: {
		ensure: async (moduleName: string) => ({module: moduleName, status: 'unavailable'}),
		pendingUpdate: async () => null,
		applyPendingUpdate: async () => false,
		onPendingUpdateChanged: noopUnsubscribe,
		confirmLaunch: async () => {},
	},
	desktopUpdate: {
		state: () => invoke<DesktopUpdateStatePayload>('get_desktop_update_state'),
		start: () => invoke<void>('apply_desktop_update'),
		onStateChanged: (callback: (state: DesktopUpdateStatePayload) => void): Unsubscribe =>
			subscribeTauriEvent<DesktopUpdateStatePayload>('fluxer://desktop-update-state', callback),
	},

	desktopHandoff: {
		initiate: (instance: {apiEndpoint: string; apiVersion: number; webAppEndpoint: string}) =>
			invoke('handoff_initiate', {instance}),
		status: async (code: string) => {
			const res = await invoke<{status: string; token?: string}>('handoff_status', {code});
			if (res?.status === 'completed' && res.token) {
				lastKnownAuthToken = res.token;
			}
			return res;
		},
	},
	reportLastRoute: (routePath: string) => {
		try {
			localStorage.setItem('fluxer:last-route', routePath);
		} catch {
			// ignore storage errors
		}
	},
	setApiAttachmentAuthorization: async (apiEndpoint: string, token: string | null) => {
		setAuthTokenForEndpoint(apiEndpoint, token);
		return true;
	},
	reportInstanceProductName: () => {},
	notifyFirstContentPainted: () => {},
};

Object.defineProperty(window, 'electron', {
	value: api,
	writable: false,
	configurable: false,
});

// Route cross-origin HTTP(S) requests through Rust to avoid WebView2 CORS / INVALID_API_ORIGIN blocks.
(() => {
	function isCrossOriginHttp(rawUrl: string): boolean {
		try {
			const parsed = new URL(rawUrl, window.location.href);
			if (parsed.hostname === 'ipc.localhost' || parsed.hostname === 'tauri.localhost') {
				return false;
			}
			return (
				(parsed.protocol === 'https:' || parsed.protocol === 'http:') &&
				parsed.origin !== window.location.origin
			);
		} catch {
			return false;
		}
	}

	interface ProxyResp {
		status: number;
		headers: Record<string, string>;
		body: string;
	}

	function isFluxerApiPath(url: URL): boolean {
		return (
			authTokensByOrigin.has(url.origin) ||
			url.pathname.includes('/api/') ||
			/(?:^|\/)v\d+\//.test(url.pathname)
		);
	}

	function attachFluxerAuthHeaders(url: string, headers: Record<string, string>): void {
		try {
			const parsed = new URL(url, window.location.href);
			if (!isFluxerApiPath(parsed)) return;
			const hasAuth = Object.keys(headers).some((k) => k.toLowerCase() === 'authorization');
			if (!hasAuth) {
				const token = authTokensByOrigin.get(parsed.origin) ?? resolveFallbackToken();
				if (token) {
					headers['Authorization'] = token;
				}
			}
			if (!Object.keys(headers).some((k) => k.toLowerCase() === 'x-fluxer-features')) {
				headers['X-Fluxer-Features'] = 'view_channel_members_permission,channel_threads,stage_channels,polls';
			}
			if (!Object.keys(headers).some((k) => k.toLowerCase() === 'x-fluxer-capabilities')) {
				headers['X-Fluxer-Capabilities'] = 'guild_visits,gift_links';
			}
		} catch {
			// ignore
		}
	}

	const nativeFetch = window.fetch.bind(window);
	window.fetch = async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
		const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
		if (!isCrossOriginHttp(url)) {
			return nativeFetch(input, init);
		}
		const method = init?.method ?? (input instanceof Request ? input.method : 'GET');
		const headers: Record<string, string> = {};
		const rawHeaders = init?.headers ?? (input instanceof Request ? input.headers : undefined);
		if (rawHeaders) {
			new Headers(rawHeaders).forEach((v, k) => {
				headers[k] = v;
			});
		}
		attachFluxerAuthHeaders(url, headers);
		let body: string | null = null;
		if (typeof init?.body === 'string') {
			body = init.body;
		} else if (init?.body != null) {
			return nativeFetch(input, init);
		}

		const resp = await invoke<ProxyResp>('proxy_http', {
			req: {url, method, headers, body},
		});
		const nullBody = resp.status === 204 || resp.status === 205 || resp.status === 304;
		return new Response(nullBody ? null : resp.body, {
			status: resp.status,
			headers: resp.headers,
		});
	};

	const NativeXHR = window.XMLHttpRequest;
	class ProxiedXHR extends NativeXHR {
		private _proxyMethod = 'GET';
		private _proxyUrl = '';
		private _proxyHeaders: Record<string, string> = {};
		private _isProxied = false;
		private _respStatus = 0;
		private _respHeaders: Record<string, string> = {};
		private _respBody = '';
		private _readyStateOverride: number | null = null;
		private _responseTypeOverride: XMLHttpRequestResponseType = '';
		private _aborted = false;
		private _timeoutOverride = 0;

		override open(
			method: string,
			url: string | URL,
			async = true,
			username?: string | null,
			password?: string | null,
		): void {
			const urlStr = typeof url === 'string' ? url : url.href;
			this._proxyMethod = method;
			this._proxyUrl = new URL(urlStr, window.location.href).href;
			this._proxyHeaders = {};
			this._aborted = false;
			this._isProxied = async && isCrossOriginHttp(this._proxyUrl);
			if (this._isProxied) {
				this._readyStateOverride = 1;
			} else {
				this._readyStateOverride = null;
				super.open(method, urlStr, async, username ?? null, password ?? null);
			}
		}

		override setRequestHeader(name: string, value: string): void {
			if (this._isProxied) {
				this._proxyHeaders[name] = value;
			} else {
				super.setRequestHeader(name, value);
			}
		}

		override get timeout(): number {
			return this._isProxied ? this._timeoutOverride : super.timeout;
		}

		override set timeout(val: number) {
			if (this._isProxied) {
				this._timeoutOverride = val;
			} else {
				super.timeout = val;
			}
		}

		override get readyState(): number {
			return this._readyStateOverride ?? super.readyState;
		}

		override get status(): number {
			return this._isProxied ? this._respStatus : super.status;
		}

		override get statusText(): string {
			return this._isProxied ? (this._respStatus >= 200 && this._respStatus < 300 ? 'OK' : '') : super.statusText;
		}

		override get responseText(): string {
			return this._isProxied ? this._respBody : super.responseText;
		}

		override get response(): unknown {
			if (!this._isProxied) return super.response;
			if (this._responseTypeOverride === 'json') {
				try {
					return JSON.parse(this._respBody);
				} catch {
					return null;
				}
			}
			if (this._responseTypeOverride === 'blob') {
				return new Blob([this._respBody], {
					type: this._respHeaders['content-type'] ?? 'application/octet-stream',
				});
			}
			if (this._responseTypeOverride === 'arraybuffer') {
				return new TextEncoder().encode(this._respBody).buffer;
			}
			return this._respBody;
		}

		override get responseType(): XMLHttpRequestResponseType {
			return this._isProxied ? this._responseTypeOverride : super.responseType;
		}

		override set responseType(val: XMLHttpRequestResponseType) {
			if (this._isProxied) {
				this._responseTypeOverride = val;
			} else {
				super.responseType = val;
			}
		}

		override get responseURL(): string {
			return this._isProxied ? this._proxyUrl : super.responseURL;
		}

		override getResponseHeader(name: string): string | null {
			if (!this._isProxied) return super.getResponseHeader(name);
			return this._respHeaders[name.toLowerCase()] ?? null;
		}

		override getAllResponseHeaders(): string {
			if (!this._isProxied) return super.getAllResponseHeaders();
			return Object.entries(this._respHeaders)
				.map(([k, v]) => `${k}: ${v}`)
				.join('\r\n');
		}

		override abort(): void {
			if (!this._isProxied) {
				super.abort();
				return;
			}
			this._aborted = true;
			this._readyStateOverride = 4;
			this.dispatchEvent(new Event('readystatechange'));
			this.dispatchEvent(new ProgressEvent('abort'));
			this.dispatchEvent(new ProgressEvent('loadend'));
		}

		override send(body?: Document | XMLHttpRequestBodyInit | null): void {
			if (!this._isProxied) {
				super.send(body);
				return;
			}
			if (body != null && typeof body !== 'string') {
				super.open(this._proxyMethod, this._proxyUrl, true);
				for (const [k, v] of Object.entries(this._proxyHeaders)) {
					super.setRequestHeader(k, v);
				}
				this._isProxied = false;
				super.send(body);
				return;
			}
			const headers = {...this._proxyHeaders};
			attachFluxerAuthHeaders(this._proxyUrl, headers);
			void invoke<ProxyResp>('proxy_http', {
				req: {
					url: this._proxyUrl,
					method: this._proxyMethod,
					headers,
					body: body ?? null,
					timeoutMs: this._timeoutOverride > 0 ? this._timeoutOverride : null,
				},
			})
				.then((resp) => {
					if (this._aborted) return;
					if (resp.status >= 400) {
						console.warn('[FluxerTauriProxy] XHR error', resp.status, this._proxyMethod, this._proxyUrl);
					}
					this._respStatus = resp.status;
					this._respHeaders = resp.headers;
					this._respBody = resp.body;
					this._readyStateOverride = 4;
					this.dispatchEvent(new Event('readystatechange'));
					this.dispatchEvent(new ProgressEvent('load'));
					this.dispatchEvent(new ProgressEvent('loadend'));
				})
				.catch((err) => {
					if (this._aborted) return;
					console.error('[FluxerTauriProxy] XHR invoke failed', this._proxyMethod, this._proxyUrl, err);
					this._respStatus = 0;
					this._readyStateOverride = 4;
					const msg = String(err).toLowerCase();
					const isTimeout = msg.includes('timed out') || msg.includes('timeout');
					this.dispatchEvent(new Event('readystatechange'));
					this.dispatchEvent(new ProgressEvent(isTimeout ? 'timeout' : 'error'));
					this.dispatchEvent(new ProgressEvent('loadend'));
				});
		}
	}
	window.XMLHttpRequest = ProxiedXHR;
})();

// Native screen/window video capture replacing WebView2's getDisplayMedia picker & sharing banner.
(() => {
	if (typeof navigator === 'undefined' || !navigator.mediaDevices) return;
	// Live capture + WebRTC FPS debug stats (toggle overlay with Ctrl+Shift+F)
	const activePeerConnections = new Set<RTCPeerConnection>();
	const OrigRtcPc = window.RTCPeerConnection;
	if (typeof OrigRtcPc === 'function') {
		const WrappedRtcPc = function (this: RTCPeerConnection, ...args: ConstructorParameters<typeof RTCPeerConnection>) {
			const pc = new OrigRtcPc(...args);
			activePeerConnections.add(pc);
			pc.addEventListener('connectionstatechange', () => {
				if (pc.connectionState === 'closed') {
					activePeerConnections.delete(pc);
				}
			});
			return pc;
		} as unknown as typeof RTCPeerConnection;
		WrappedRtcPc.prototype = OrigRtcPc.prototype;
		Object.setPrototypeOf(WrappedRtcPc, OrigRtcPc);
		window.RTCPeerConnection = WrappedRtcPc;
	}

	const captureStats = {
		active: false,
		captureFps: 0,
		droppedFrames: 0,
		width: 0,
		height: 0,
		format: '',
		transport: '',
		targetFps: 0,
		webrtcFps: 0,
		codec: '',
		limitReason: '',
		bitrateKbps: 0,
	};
	(window as unknown as Record<string, unknown>).__fluxerCaptureStats = captureStats;
	let capFrameCounter = 0;
	let capDropCounter = 0;
	let lastCapStatAt = performance.now();
	let prevOutBytes = 0;
	let prevOutAt = 0;
	let hudVisible = false;
	let hudEl: HTMLDivElement | null = null;

	const toggleFpsHud = () => {
		hudVisible = !hudVisible;
		if (!hudVisible && hudEl) {
			hudEl.remove();
			hudEl = null;
			return;
		}
		if (hudVisible && !hudEl && document.body) {
			const el = document.createElement('div');
			el.id = 'fluxer-tauri-fps-hud';
			el.style.cssText =
				'position:fixed;top:10px;left:10px;z-index:999999;pointer-events:none;background:rgba(12,14,18,0.82);color:#d7f9e9;font:12px/1.45 Consolas,monospace;padding:8px 10px;border-radius:6px;border:1px solid rgba(255,255,255,0.14);white-space:pre;';
			el.textContent = 'Fluxer FPS HUD (Ctrl+Shift+F)';
			document.body.appendChild(el);
			hudEl = el;
		}
	};
	window.addEventListener('keydown', (e) => {
		if (e.ctrlKey && e.shiftKey && (e.code === 'KeyF' || e.key.toLowerCase() === 'f' || e.key.toLowerCase() === 'а')) {
			e.preventDefault();
			toggleFpsHud();
		}
	});

	window.setInterval(() => {
		const now = performance.now();
		const dt = (now - lastCapStatAt) / 1000;
		if (dt >= 0.4) {
			captureStats.captureFps = Math.round(capFrameCounter / dt);
			captureStats.droppedFrames = capDropCounter;
			capFrameCounter = 0;
			capDropCounter = 0;
			lastCapStatAt = now;
		}
		if (!hudVisible || !hudEl) return;

		void (async () => {
			for (const pc of activePeerConnections) {
				if (pc.connectionState === 'closed') continue;
				try {
					const stats = await pc.getStats();
					stats.forEach((report) => {
						if (report.type === 'outbound-rtp' && report.kind === 'video' && !report.isRemote) {
							const r = report as RTCOutboundRtpStreamStats & {
								qualityLimitationReason?: string;
								framesPerSecond?: number;
								codecId?: string;
								bytesSent?: number;
							};
							if (typeof r.framesPerSecond === 'number') {
								captureStats.webrtcFps = Math.round(r.framesPerSecond);
							}
							captureStats.limitReason = r.qualityLimitationReason ?? 'none';
							if (typeof r.bytesSent === 'number') {
								if (prevOutAt > 0 && now > prevOutAt) {
									captureStats.bitrateKbps = Math.round(((r.bytesSent - prevOutBytes) * 8) / (now - prevOutAt));
								}
								prevOutBytes = r.bytesSent;
								prevOutAt = now;
							}
							if (r.codecId) {
								const c = stats.get(r.codecId) as {mimeType?: string} | undefined;
								if (c?.mimeType) {
									captureStats.codec = c.mimeType.replace('video/', '');
								}
							}
						}
					});
				} catch {
					// ignore
				}
			}
			if (hudEl) {
				hudEl.textContent =
					`Capture: ${captureStats.captureFps} fps (target ${captureStats.targetFps}, drop ${captureStats.droppedFrames})\n` +
					`Source : ${captureStats.width}x${captureStats.height} ${captureStats.format} via ${captureStats.transport || '-'}\n` +
					`WebRTC : ${captureStats.webrtcFps} fps | ${captureStats.codec || '-'} | ${captureStats.bitrateKbps} kbps | limit: ${captureStats.limitReason || '-'}`;
			}
		})();
	}, 500);

	const nativeGetDisplayMedia = navigator.mediaDevices.getDisplayMedia?.bind(navigator.mediaDevices);

	navigator.mediaDevices.getDisplayMedia = async (options?: DisplayMediaStreamOptions): Promise<MediaStream> => {
		if (displayMediaListeners.size === 0) {
			if (nativeGetDisplayMedia) return nativeGetDisplayMedia(options);
			throw new Error('Display media unavailable');
		}

		const requestId = `tauri-dm-${++displayMediaReqSeq}`;
		const audioRequested = Boolean(options?.audio);
		const selectionPromise = new Promise<{sourceId: string | null; withAudio: boolean}>((resolve) => {
			pendingDisplayMediaSelections.set(requestId, {resolve});
			setTimeout(() => {
				if (pendingDisplayMediaSelections.has(requestId)) {
					pendingDisplayMediaSelections.delete(requestId);
					resolve({sourceId: null, withAudio: false});
				}
			}, 5000);
		});

		for (const listener of displayMediaListeners) {
			try {
				listener(requestId, {
					audioRequested,
					videoRequested: true,
					supportsLoopbackAudio: false,
				});
			} catch {
				// ignore listener errors
			}
		}

		const selection = await selectionPromise;
		if (!selection.sourceId) {
			throw new DOMException('Permission denied', 'NotAllowedError');
		}

		const extractConstraintVal = (val: unknown, fallback: number): number => {
			if (typeof val === 'number' && Number.isFinite(val) && val > 0) return val;
			if (typeof val === 'object' && val !== null) {
				const r = val as ConstrainDoubleRange;
				const n = Number(r.exact ?? r.ideal ?? r.max ?? r.min ?? 0);
				if (Number.isFinite(n) && n > 0) return n;
			}
			return fallback;
		};
		const videoConstraints = typeof options?.video === 'object' ? options.video : undefined;
		const reqWidth = extractConstraintVal(videoConstraints?.width, 1280);
		const reqHeight = extractConstraintVal(videoConstraints?.height, 720);
		const reqFps = extractConstraintVal(videoConstraints?.frameRate, 30);

		const GeneratorCtor = (globalThis as {MediaStreamTrackGenerator?: typeof MediaStreamTrackGenerator})
			.MediaStreamTrackGenerator;
		const VideoFrameCtor = (globalThis as {VideoFrame?: typeof VideoFrame}).VideoFrame;

		const channel = new Channel<ArrayBuffer>();
		let stopped = false;
		let videoTrack: MediaStreamTrack;
		let writer: WritableStreamDefaultWriter<VideoFrame> | null = null;
		let canvas: HTMLCanvasElement | null = null;
		let ctx: CanvasRenderingContext2D | null = null;
		let imgData: ImageData | null = null;

		if (GeneratorCtor && VideoFrameCtor) {
			const generator = new GeneratorCtor({kind: 'video'});
			videoTrack = generator;
			writer = generator.writable.getWriter();
		} else {
			canvas = document.createElement('canvas');
			canvas.width = reqWidth || 1280;
			canvas.height = reqHeight || 720;
			ctx = canvas.getContext('2d');
			const canvasStream = canvas.captureStream(reqFps || 30);
			videoTrack = canvasStream.getVideoTracks()[0];
		}

		let sessionId: number | null = null;
		let ws: WebSocket | null = null;
		let loggedFirstFrame = false;

		const handleFramePacket = (rawBuffer: unknown, fromChannel: boolean) => {
			if (fromChannel) {
				void invoke('ack_screen_capture_frame', {sessionId: sessionId ?? 0});
			}
			if (stopped) return;
			let bytes: Uint8Array;
			if (rawBuffer instanceof ArrayBuffer) {
				bytes = new Uint8Array(rawBuffer);
			} else if (ArrayBuffer.isView(rawBuffer)) {
				bytes = new Uint8Array(rawBuffer.buffer, rawBuffer.byteOffset, rawBuffer.byteLength);
			} else {
				return;
			}
			if (bytes.byteLength < 12) return;
			const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
			const width = view.getUint32(0, true);
			const height = view.getUint32(4, true);
			const fmt = view.getUint32(8, true); // 0 = BGRA, 1 = NV12
			const isNv12 = fmt === 1;
			const pixelBytes = isNv12 ? (width * height * 3) / 2 : width * height * 4;
			if (width === 0 || height === 0 || bytes.byteLength < 12 + pixelBytes) return;
			const pixels = bytes.subarray(12, 12 + pixelBytes);

			if (!loggedFirstFrame) {
				loggedFirstFrame = true;
				console.debug('[FluxerTauriCapture] first frame', width, height, isNv12 ? 'NV12' : 'BGRA', fromChannel ? 'channel' : 'ws');
			}
			captureStats.active = true;
			captureStats.width = width;
			captureStats.height = height;
			captureStats.format = isNv12 ? 'NV12' : 'BGRA';
			captureStats.transport = fromChannel ? 'channel' : 'ws';

			if (writer && VideoFrameCtor) {
				if (writer.desiredSize !== null && writer.desiredSize <= 0) {
					capDropCounter++;
					return;
				}
				capFrameCounter++;
				try {
					const frame = new VideoFrameCtor(pixels, {
						format: isNv12 ? 'NV12' : 'BGRA',
						codedWidth: width,
						codedHeight: height,
						timestamp: Math.round(performance.now() * 1000),
					});
					void writer
						.write(frame)
						.catch(() => {})
						.finally(() => {
							try {
								frame.close();
							} catch {
								// ignore
							}
						});
				} catch {
					// ignore frame write errors
				}
			} else if (canvas && ctx && !isNv12) {
				if (canvas.width !== width || canvas.height !== height) {
					canvas.width = width;
					canvas.height = height;
					imgData = null;
				}
				if (!imgData) {
					imgData = new ImageData(width, height);
				}
				imgData.data.set(pixels);
				ctx.putImageData(imgData, 0, 0);
			}
		};

		channel.onmessage = (rawBuffer: unknown) => handleFramePacket(rawBuffer, true);

		const origStop = videoTrack.stop.bind(videoTrack);
		videoTrack.stop = () => {
			if (!stopped) {
				stopped = true;
				captureStats.active = false;
				if (ws) {
					try {
						ws.close();
					} catch {
						// ignore
					}
					ws = null;
				}
				if (sessionId !== null) {
					void invoke('stop_screen_capture', {sessionId});
				}
				if (writer) {
					void writer.close().catch(() => {});
				}
			}
			origStop();
		};
		const origApplyConstraints = videoTrack.applyConstraints?.bind(videoTrack);
		videoTrack.applyConstraints = async (next?: MediaTrackConstraints) => {
			if (next && typeof next === 'object' && sessionId !== null) {
				const w = extractConstraintVal(next.width, 0);
				const h = extractConstraintVal(next.height, 0);
				const f = extractConstraintVal(next.frameRate, 0);
				if (f > 0) {
					captureStats.targetFps = Math.round(f);
				}
				void invoke('update_screen_capture', {
					sessionId,
					maxWidth: w > 0 ? Math.round(w) : null,
					maxHeight: h > 0 ? Math.round(h) : null,
					fps: f > 0 ? Math.round(f) : null,
				});
			}
			if (origApplyConstraints) {
				try {
					await origApplyConstraints(next);
				} catch {
					// ignore generator constraint errors
				}
			}
		};
		videoTrack.addEventListener('ended', () => {
			if (!stopped) {
				stopped = true;
				if (sessionId !== null) {
					void invoke('stop_screen_capture', {sessionId});
				}
			}
		});

		captureStats.targetFps = Math.round(reqFps || 30);
		const started = await invoke<{sessionId: number; wsPort: number; wsToken: string}>(
			'start_screen_capture',
			{
				sourceId: selection.sourceId,
				maxWidth: Math.round(reqWidth || 1280),
				maxHeight: Math.round(reqHeight || 720),
				fps: Math.round(reqFps || 30),
				onFrame: channel,
			},
		);
		sessionId = started.sessionId;
		if (started.wsPort > 0) {
			try {
				const sock = new WebSocket(`ws://127.0.0.1:${started.wsPort}/?token=${started.wsToken}`);
				sock.binaryType = 'arraybuffer';
				sock.onmessage = (ev) => handleFramePacket(ev.data, false);
				sock.onerror = () => {
					try {
						sock.close();
					} catch {
						// ignore
					}
				};
				ws = sock;
			} catch {
				// WebSocket blocked or unavailable; Channel fallback handles frames automatically
			}
		}

		return new MediaStream([videoTrack]);
	};

	// Auto-crop black letterbox/pillarbox bars on live stream <video> elements (32:9 / 21:9 ultrawide friendly)
	const installUltrawideStreamCropper = () => {
		const SAMPLE_W = 64;
		const SAMPLE_H = 36;
		const sampleCanvas = document.createElement('canvas');
		sampleCanvas.width = SAMPLE_W;
		sampleCanvas.height = SAMPLE_H;
		const sampleCtx = sampleCanvas.getContext('2d', {willReadFrequently: true});
		if (!sampleCtx) return;

		const detectVideoBars = (video: HTMLVideoElement) => {
			if (video.videoWidth < 320 || video.videoHeight < 180) return null;
			if (video.clientWidth < 120 || video.clientHeight < 90) return null;
			try {
				sampleCtx.drawImage(video, 0, 0, SAMPLE_W, SAMPLE_H);
				const data = sampleCtx.getImageData(0, 0, SAMPLE_W, SAMPLE_H).data;
				const isDark = (x: number, y: number) => {
					const idx = (y * SAMPLE_W + x) * 4;
					return data[idx] <= 18 && data[idx + 1] <= 18 && data[idx + 2] <= 18;
				};
				let centerMax = 0;
				for (let y = 10; y < SAMPLE_H - 10; y++) {
					for (let x = 16; x < SAMPLE_W - 16; x++) {
						const idx = (y * SAMPLE_W + x) * 4;
						const m = Math.max(data[idx], data[idx + 1], data[idx + 2]);
						if (m > centerMax) centerMax = m;
					}
				}
				if (centerMax < 28) return null;

				const rowDark = (y: number) => {
					for (let x = 4; x < SAMPLE_W - 4; x += 2) {
						if (!isDark(x, y)) return false;
					}
					return true;
				};
				const colDark = (x: number) => {
					for (let y = 3; y < SAMPLE_H - 3; y += 2) {
						if (!isDark(x, y)) return false;
					}
					return true;
				};

				let top = 0;
				while (top < SAMPLE_H / 3 && rowDark(top)) top++;
				let bottom = SAMPLE_H - 1;
				while (bottom > (SAMPLE_H * 2) / 3 && rowDark(bottom)) bottom--;
				let left = 0;
				while (left < SAMPLE_W / 3 && colDark(left)) left++;
				let right = SAMPLE_W - 1;
				while (right > (SAMPLE_W * 2) / 3 && colDark(right)) right--;

				const x0 = left / SAMPLE_W;
				const y0 = top / SAMPLE_H;
				const x1 = (right + 1) / SAMPLE_W;
				const y1 = (bottom + 1) / SAMPLE_H;
				const barW = x0 + (1 - x1);
				const barH = y0 + (1 - y1);
				if (barW < 0.04 && barH < 0.04) return null;
				if (x1 - x0 < 0.4 || y1 - y0 < 0.35) return null;
				return {
					x0: barW >= 0.04 ? x0 : 0,
					y0: barH >= 0.04 ? y0 : 0,
					x1: barW >= 0.04 ? x1 : 1,
					y1: barH >= 0.04 ? y1 : 1,
				};
			} catch {
				return null;
			}
		};

		if (!document.getElementById('fluxer-tauri-ultrawide-style')) {
			const st = document.createElement('style');
			st.id = 'fluxer-tauri-ultrawide-style';
			st.textContent = `
				[data-fluxer-aspect-adjusted="1"] {
					margin: auto !important;
					align-self: center !important;
				}
				[data-fluxer-aspect-parent="1"] {
					align-items: center !important;
					justify-content: center !important;
					margin-block: auto !important;
				}
			`;
			document.head?.appendChild(st);
		}

		const processVideo = (video: HTMLVideoElement) => {
			if (video.paused || video.ended || video.readyState < 1) return;
			if (!(video.srcObject instanceof MediaStream)) return;
			if (video.closest('[role="dialog"]')) return;
			const vW = video.videoWidth;
			const vH = video.videoHeight;
			if (vW < 320 || vH < 180) return;

			const crop = video.readyState >= 2 ? detectVideoBars(video) : null;
			const effW = vW * (crop ? crop.x1 - crop.x0 : 1);
			const effH = vH * (crop ? crop.y1 - crop.y0 : 1);
			const effAspect = effH > 0 ? effW / effH : vW / vH;

			let anc: HTMLElement | null = video.parentElement;
			for (let depth = 0; anc && depth < 7; depth++, anc = anc.parentElement) {
				const cs = getComputedStyle(anc);
				const hasAspectLock = cs.aspectRatio && cs.aspectRatio !== 'auto';
				const cls = typeof anc.className === 'string' ? anc.className : '';
				const isFocusViewport =
					cls.includes('focusLayoutMain') ||
					cls.includes('focusExpandedMainGridViewport') ||
					cls.includes('focusMain') ||
					hasAspectLock;
				if (!isFocusViewport) continue;
				if (anc.clientWidth < 260) continue;

				if (effAspect > 1.85) {
					const ratioStr = effAspect.toFixed(6);
					anc.style.setProperty('--focus-main-aspect-ratio-value', ratioStr);
					anc.style.aspectRatio = ratioStr;
					if (cls.includes('focusExpandedMainGridViewport')) {
						anc.style.maxWidth = '100%';
						anc.style.width = `min(100%, calc(var(--focus-expanded-main-max-height, 100cqh) * ${ratioStr}))`;
					} else if (!cls.includes('focusLayoutMain')) {
						anc.style.maxWidth = '100%';
					}
					anc.dataset.fluxerAspectAdjusted = '1';
					if (anc.parentElement) {
						anc.parentElement.dataset.fluxerAspectParent = '1';
					}
				} else if (anc.dataset.fluxerAspectAdjusted === '1') {
					anc.style.removeProperty('--focus-main-aspect-ratio-value');
					anc.style.aspectRatio = '';
					anc.style.maxWidth = '';
					anc.style.width = '';
					delete anc.dataset.fluxerAspectAdjusted;
					if (anc.parentElement) {
						delete anc.parentElement.dataset.fluxerAspectParent;
					}
				}
			}

			const parent = video.parentElement;
			if (!crop) {
				if (video.dataset.fluxerCropped === '1') {
					video.style.transform = '';
					video.style.transformOrigin = '';
					delete video.dataset.fluxerCropped;
				}
				return;
			}

			const wEl = video.clientWidth;
			const hEl = video.clientHeight;
			if (wEl <= 0 || hEl <= 0) return;

			const scale0 = Math.min(wEl / vW, hEl / vH);
			const renW = vW * scale0;
			const renH = vH * scale0;
			const actW = renW * (crop.x1 - crop.x0);
			const actH = renH * (crop.y1 - crop.y0);
			if (actW <= 0 || actH <= 0) return;

			const zoom = Math.min(wEl / actW, hEl / actH, 2.5);
			if (zoom <= 1.03) {
				if (video.dataset.fluxerCropped === '1') {
					video.style.transform = '';
					video.style.transformOrigin = '';
					delete video.dataset.fluxerCropped;
				}
				return;
			}

			const cx = (crop.x0 + crop.x1) / 2;
			const cy = (crop.y0 + crop.y1) / 2;
			const tx = (0.5 - cx) * renW;
			const ty = (0.5 - cy) * renH;
			if (parent && getComputedStyle(parent).overflow !== 'hidden') {
				parent.style.overflow = 'hidden';
			}
			video.style.transformOrigin = 'center center';
			video.style.transform = `scale(${zoom.toFixed(4)}) translate(${tx.toFixed(1)}px, ${ty.toFixed(1)}px)`;
			video.dataset.fluxerCropped = '1';
		};

		const bindVideo = (video: HTMLVideoElement) => {
			if (video.dataset.fluxerBound === '1') return;
			video.dataset.fluxerBound = '1';
			video.addEventListener('loadedmetadata', () => processVideo(video));
			video.addEventListener('resize', () => processVideo(video));
			video.addEventListener('playing', () => processVideo(video));
			processVideo(video);
		};

		const observer = new MutationObserver((mutations) => {
			for (const m of mutations) {
				for (const node of m.addedNodes) {
					if (node instanceof HTMLVideoElement) {
						bindVideo(node);
					} else if (node instanceof HTMLElement) {
						for (const v of node.querySelectorAll('video')) {
							bindVideo(v);
						}
					}
				}
			}
		});
		if (document.body) {
			observer.observe(document.body, {childList: true, subtree: true});
		}

		window.setInterval(() => {
			if (document.hidden) return;
			for (const video of document.querySelectorAll('video')) {
				bindVideo(video);
				processVideo(video);
			}
		}, 600);
	};

	if (document.readyState === 'loading') {
		window.addEventListener('DOMContentLoaded', installUltrawideStreamCropper, {once: true});
	} else {
		installUltrawideStreamCropper();
	}
})();
