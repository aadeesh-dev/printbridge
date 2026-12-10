import { useCallback, useEffect, useId, useMemo, useRef, useState } from 'react';
import {
  CheckGlyph,
  ClockGlyph,
  CopyGlyph,
  LaserPrinterIllustration,
  PrinterGlyph,
  RefreshGlyph,
  StethoscopeGlyph,
  TrashGlyph,
  WrenchGlyph,
} from './components/Icons';
import type {
  ActionResult,
  DashboardSnapshot,
  DoctorCheck,
  ThemeMode,
} from './types';

type OnboardingTab = 'ios' | 'macos' | 'winlinux';

const THEME_STORAGE_KEY = 'printbridge-theme-mode';
const DAY_START_KEY = 'printbridge-day-start';
const NIGHT_START_KEY = 'printbridge-night-start';

function parseTimeToMinutes(val: string, fallback: number): number {
  const parts = val.split(':');
  if (parts.length !== 2) return fallback;
  const h = Number(parts[0]);
  const m = Number(parts[1]);
  if (!Number.isFinite(h) || !Number.isFinite(m) || h < 0 || h > 23 || m < 0 || m > 59) {
    return fallback;
  }
  return h * 60 + m;
}

function isAutoDaytime(dayStart: string, nightStart: string, now = new Date()): boolean {
  const mins = now.getHours() * 60 + now.getMinutes();
  const ds = parseTimeToMinutes(dayStart, 390); // 06:30
  const ns = parseTimeToMinutes(nightStart, 1110); // 18:30
  return ds < ns ? mins >= ds && mins < ns : mins >= ds || mins < ns;
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

function readStoredThemeMode(): ThemeMode {
  try {
    const val = localStorage.getItem(THEME_STORAGE_KEY);
    if (val === 'system' || val === 'auto' || val === 'light' || val === 'dark') {
      return val;
    }
  } catch {
    // ignore storage errors
  }
  return 'system';
}

export function App() {
  const [snapshot, setSnapshot] = useState<DashboardSnapshot | null>(null);
  const [sseConnected, setSseConnected] = useState(false);
  const [busyAction, setBusyAction] = useState<string | null>(null);
  const [banner, setBanner] = useState<{ ok: boolean; text: string } | null>(null);
  const [doctorChecks, setDoctorChecks] = useState<DoctorCheck[] | null>(null);
  const [activeTab, setActiveTab] = useState<OnboardingTab>('ios');
  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  // 4-mode theme state: System, Auto (time-based), Light, Dark
  const [themeMode, setThemeMode] = useState<ThemeMode>(readStoredThemeMode);
  const [systemDark, setSystemDark] = useState<boolean>(() =>
    window.matchMedia('(prefers-color-scheme: dark)').matches
  );
  const [dayStart, setDayStart] = useState<string>(() => {
    try {
      return localStorage.getItem(DAY_START_KEY) || '06:30';
    } catch {
      return '06:30';
    }
  });
  const [nightStart, setNightStart] = useState<string>(() => {
    try {
      return localStorage.getItem(NIGHT_START_KEY) || '18:30';
    } catch {
      return '18:30';
    }
  });
  const [autoDay, setAutoDay] = useState<boolean>(() => isAutoDaytime(dayStart, nightStart));
  const [showSchedulePopover, setShowSchedulePopover] = useState(false);

  const tabBaseId = useId();
  const schedulePopoverId = useId();
  const tabRefs = useRef<Record<OnboardingTab, HTMLButtonElement | null>>({
    ios: null,
    macos: null,
    winlinux: null,
  });

  // Live OS color-scheme listener + 1-minute Auto schedule ticker + cross-tab storage sync
  useEffect(() => {
    const mq = window.matchMedia('(prefers-color-scheme: dark)');
    const onMq = () => setSystemDark(mq.matches);
    mq.addEventListener('change', onMq);

    const tick = () => setAutoDay(isAutoDaytime(dayStart, nightStart));
    tick();
    const timer = window.setInterval(tick, 60_000);

    const onStorage = (e: StorageEvent) => {
      if (e.key === THEME_STORAGE_KEY && e.newValue) {
        if (
          e.newValue === 'system' ||
          e.newValue === 'auto' ||
          e.newValue === 'light' ||
          e.newValue === 'dark'
        ) {
          setThemeMode(e.newValue);
        }
      }
    };
    window.addEventListener('storage', onStorage);

    return () => {
      mq.removeEventListener('change', onMq);
      window.clearInterval(timer);
      window.removeEventListener('storage', onStorage);
    };
  }, [dayStart, nightStart]);

  const effectiveScheme: 'light' | 'dark' = useMemo(() => {
    if (themeMode === 'dark') return 'dark';
    if (themeMode === 'light') return 'light';
    if (themeMode === 'auto') return autoDay ? 'light' : 'dark';
    return systemDark ? 'dark' : 'light';
  }, [themeMode, autoDay, systemDark]);

  // Sync <meta name="color-scheme"> and <meta name="theme-color"> dynamically
  useEffect(() => {
    const csMeta = document.querySelector('meta[name="color-scheme"]');
    if (csMeta) {
      csMeta.setAttribute('content', themeMode === 'system' ? 'light dark' : effectiveScheme);
    }
    const tcMeta = document.querySelector('meta[name="theme-color"]');
    if (tcMeta) {
      tcMeta.setAttribute('content', effectiveScheme === 'dark' ? '#000000' : '#F5F5F7');
    }
  }, [themeMode, effectiveScheme]);

  const selectThemeMode = (mode: ThemeMode) => {
    setThemeMode(mode);
    if (mode !== 'auto') {
      setShowSchedulePopover(false);
    }
    try {
      localStorage.setItem(THEME_STORAGE_KEY, mode);
    } catch {
      // ignore storage errors
    }
  };

  const updateSchedule = (nextDay: string, nextNight: string) => {
    setDayStart(nextDay);
    setNightStart(nextNight);
    setAutoDay(isAutoDaytime(nextDay, nextNight));
    try {
      localStorage.setItem(DAY_START_KEY, nextDay);
      localStorage.setItem(NIGHT_START_KEY, nextNight);
    } catch {
      // ignore
    }
  };

  const fetchStatus = useCallback(async () => {
    try {
      const res = await fetch('/api/status');
      if (res.ok) {
        const data: DashboardSnapshot = await res.json();
        setSnapshot(data);
      }
    } catch {
      // SSE reconnects automatically
    }
  }, []);

  useEffect(() => {
    fetchStatus();
    const es = new EventSource('/api/events');
    es.onopen = () => setSseConnected(true);
    es.onerror = () => setSseConnected(false);
    es.addEventListener('snapshot', (ev) => {
      try {
        const data: DashboardSnapshot = JSON.parse((ev as MessageEvent).data);
        setSnapshot(data);
        setSseConnected(true);
      } catch {
        // ignore malformed event
      }
    });
    return () => es.close();
  }, [fetchStatus]);

  const runAction = async (key: string, url: string, body?: unknown) => {
    setBusyAction(key);
    try {
      const res = await fetch(url, {
        method: 'POST',
        headers: body ? { 'Content-Type': 'application/json' } : undefined,
        body: body ? JSON.stringify(body) : undefined,
      });
      const data: ActionResult = await res.json();
      setBanner({ ok: Boolean(data.ok), text: String(data.message) });
      await fetchStatus();
    } catch (err) {
      setBanner({
        ok: false,
        text: err instanceof Error ? err.message : 'Action request failed',
      });
    } finally {
      setBusyAction(null);
    }
  };

  const runDoctor = async (fix: boolean) => {
    setBusyAction(fix ? 'doctor-fix' : 'doctor');
    try {
      const res = await fetch('/api/actions/doctor', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ fix }),
      });
      const checks: DoctorCheck[] = await res.json();
      setDoctorChecks(checks);
      const failures = checks.filter((c) => c.status === 'fail').length;
      const warnings = checks.filter((c) => c.status === 'warn').length;
      const fixedCount = checks.filter((c) => c.fixed).length;
      setBanner({
        ok: failures === 0,
        text: fix
          ? `Health check complete — ${fixedCount} item(s) remediated`
          : `Diagnostics complete — ${failures} error(s), ${warnings} warning(s)`,
      });
      await fetchStatus();
    } catch {
      setBanner({ ok: false, text: 'Unable to run system diagnostics' });
    } finally {
      setBusyAction(null);
    }
  };

  const copyCommand = async (key: string, cmd: string) => {
    try {
      await navigator.clipboard.writeText(cmd);
      setCopiedKey(key);
      window.setTimeout(() => setCopiedKey(null), 1800);
    } catch {
      setBanner({ ok: false, text: 'Clipboard access unavailable' });
    }
  };

  const handleTabKeyDown = (e: React.KeyboardEvent, current: OnboardingTab) => {
    const order: OnboardingTab[] = ['ios', 'macos', 'winlinux'];
    const idx = order.indexOf(current);
    let next: OnboardingTab | null = null;
    if (e.key === 'ArrowRight') next = order[(idx + 1) % order.length];
    else if (e.key === 'ArrowLeft') next = order[(idx - 1 + order.length) % order.length];
    else if (e.key === 'Home') next = order[0];
    else if (e.key === 'End') next = order[order.length - 1];
    if (next) {
      e.preventDefault();
      setActiveTab(next);
      tabRefs.current[next]?.focus();
    }
  };

  const primaryQueue = snapshot?.queues[0] ?? null;
  const primaryUsb = snapshot?.usb_devices[0] ?? null;

  const driverBadge = useMemo(() => {
    const family =
      primaryUsb?.resolution.kind === 'quirk_matched'
        ? primaryUsb.resolution.profile.driver_family
        : primaryUsb?.resolution.kind === 'ipp_usb_driverless'
        ? 'ipp-usb'
        : 'cups';
    const dpi = primaryQueue?.capabilities.max_dpi ?? 600;
    const paper = (
      primaryQueue?.capabilities.default_page_size ??
      snapshot?.default_page_size ??
      'a4'
    ).toUpperCase();
    return `${family} · ${dpi} DPI · ${paper}`;
  }, [primaryUsb, primaryQueue, snapshot?.default_page_size]);

  const heroTitle =
    primaryQueue?.make_model ||
    (primaryUsb
      ? `${primaryUsb.device.manufacturer} ${primaryUsb.device.product}`.trim()
      : 'No USB Printer Connected');

  const statusMeta = useMemo(() => {
    if (!primaryQueue) {
      return {
        label: primaryUsb ? 'Detected · Needs Setup' : 'Standby · Plug in USB',
        dotStyle: { backgroundColor: 'var(--apple-amber)' },
      };
    }
    switch (primaryQueue.state) {
      case 'idle':
        return {
          label: 'Ready · Idle',
          dotStyle: { backgroundColor: 'var(--apple-green)' },
        };
      case 'printing':
        return {
          label: 'Printing',
          dotStyle: { backgroundColor: 'var(--apple-amber)' },
        };
      case 'paused':
        return {
          label: 'Paused',
          dotStyle: { backgroundColor: 'var(--apple-red)' },
        };
      default:
        return {
          label: 'Unknown',
          dotStyle: { backgroundColor: 'var(--apple-text-secondary)' },
        };
    }
  }, [primaryQueue, primaryUsb]);

  const anyManualDuplex =
    snapshot?.queues.some((q) => !q.capabilities.duplex_supported) ?? true;

  const hostPill = useMemo(() => {
    const host = snapshot?.system.hostname
      ? `${snapshot.system.hostname}.local`
      : 'printbridge.local';
    const ip = snapshot?.network.primary_lan_ip;
    return ip ? `${host} · ${ip}` : host;
  }, [snapshot?.system.hostname, snapshot?.network.primary_lan_ip]);

  const hardeningPills = useMemo(() => {
    const h = snapshot?.hardening;
    return [
      { label: 'gs bbox fast-path', ok: h?.gs_bbox_fast_path ?? false },
      { label: 'usblp unlinked', ok: h?.usblp_unlinked ?? false },
      { label: 'USB autosuspend off', ok: h?.usb_autosuspend_off ?? false },
      { label: 'Wi-Fi power-save off', ok: h?.wifi_powersave_off ?? false },
      { label: 'Avahi AirPrint', ok: h?.avahi_airprint_active ?? false },
    ];
  }, [snapshot?.hardening]);

  const primaryOnboarding = snapshot?.onboarding[0] ?? null;

  return (
    <div className="min-h-screen">
      {/* Frosted Translucent Top Bar */}
      <header className="apple-topbar sticky top-0 z-30">
        <div className="mx-auto flex max-w-5xl flex-col gap-2.5 px-4 py-3 sm:flex-row sm:items-center sm:justify-between">
          {/* Row 1 Left: Brand + Host Pill + Mobile Live/Doctor */}
          <div className="flex items-center justify-between gap-3">
            <div className="flex min-w-0 items-center gap-2.5">
              <div className="apple-subcard flex h-9 w-9 shrink-0 items-center justify-center rounded-xl">
                <PrinterGlyph className="h-5 w-5" />
              </div>
              <div className="min-w-0">
                <div className="flex items-center gap-2">
                  <span className="text-[17px] font-semibold tracking-tight">PrintBridge</span>
                  <span className="apple-subcard text-apple-secondary tabular-nums hidden truncate rounded-full px-2.5 py-0.5 text-xs font-medium sm:inline-block">
                    {hostPill}
                  </span>
                </div>
                <div className="text-apple-secondary tabular-nums truncate text-[11px] sm:hidden">
                  {hostPill}
                </div>
              </div>
            </div>

            {/* Compact Live + Doctor on mobile right */}
            <div className="flex items-center gap-2 sm:hidden">
              <span className="apple-subcard inline-flex min-h-11 items-center gap-1.5 rounded-full px-3 text-xs font-medium">
                <span
                  className="h-2 w-2 rounded-full"
                  style={{
                    backgroundColor: sseConnected
                      ? 'var(--apple-green)'
                      : 'var(--apple-amber)',
                  }}
                />
                <span>{sseConnected ? 'Live' : 'Sync'}</span>
              </span>
              <button
                type="button"
                disabled={busyAction !== null}
                onClick={() => runDoctor(false)}
                aria-label="Run Doctor audit"
                className="apple-subcard apple-tap inline-flex min-h-11 min-w-11 items-center justify-center rounded-full px-3 text-xs font-medium"
              >
                <StethoscopeGlyph className="h-4 w-4" />
              </button>
            </div>
          </div>

          {/* Row 2 / Right: Live + Doctor + 4-Mode Segmented Theme Switcher */}
          <div className="relative flex items-center justify-between gap-2 sm:justify-end">
            <div className="hidden items-center gap-2 sm:flex">
              <span className="apple-subcard inline-flex min-h-11 items-center gap-1.5 rounded-full px-3 text-xs font-medium">
                <span
                  className="h-2 w-2 rounded-full"
                  style={{
                    backgroundColor: sseConnected
                      ? 'var(--apple-green)'
                      : 'var(--apple-amber)',
                  }}
                />
                <span>{sseConnected ? 'Live' : 'Reconnecting'}</span>
              </span>
              <button
                type="button"
                disabled={busyAction !== null}
                onClick={() => runDoctor(false)}
                className="apple-subcard apple-tap inline-flex min-h-11 items-center gap-1.5 rounded-full px-3.5 text-xs font-medium hover:opacity-85 disabled:opacity-50"
              >
                <StethoscopeGlyph className="h-4 w-4" />
                <span>Doctor</span>
              </button>
            </div>

            {/* Apple 4-Mode Segmented Control */}
            <div className="flex w-full items-center gap-1.5 sm:w-auto">
              <div
                role="group"
                aria-label="Appearance theme mode"
                className="apple-segmented grid w-full grid-cols-4 rounded-xl p-1 sm:w-auto"
              >
                {(['system', 'auto', 'light', 'dark'] as ThemeMode[]).map((mode) => {
                  const active = themeMode === mode;
                  const label = mode.charAt(0).toUpperCase() + mode.slice(1);
                  return (
                    <button
                      key={mode}
                      type="button"
                      aria-pressed={active}
                      title={
                        mode === 'auto'
                          ? `${autoDay ? 'Day' : 'Night'} (${dayStart}–${nightStart})`
                          : undefined
                      }
                      onClick={() => {
                        if (mode === 'auto' && themeMode === 'auto') {
                          setShowSchedulePopover((v) => !v);
                        } else {
                          selectThemeMode(mode);
                        }
                      }}
                      className={`apple-tap min-h-11 rounded-[9px] px-2.5 text-xs font-medium sm:min-w-[58px] ${
                        active ? 'apple-segmented-active' : 'text-apple-secondary'
                      }`}
                    >
                      {label}
                    </button>
                  );
                })}
              </div>

              {themeMode === 'auto' && (
                <button
                  type="button"
                  aria-expanded={showSchedulePopover}
                  aria-controls={schedulePopoverId}
                  aria-label="Configure Auto day and night hours"
                  onClick={() => setShowSchedulePopover((v) => !v)}
                  className="apple-subcard apple-tap flex min-h-11 min-w-11 shrink-0 items-center justify-center rounded-xl"
                >
                  <ClockGlyph className="h-4 w-4" />
                </button>
              )}
            </div>

            {/* Lightweight Auto Schedule Popover */}
            {themeMode === 'auto' && showSchedulePopover && (
              <div
                id={schedulePopoverId}
                role="dialog"
                aria-label="Auto appearance schedule"
                className="apple-card absolute right-0 top-[calc(100%+8px)] z-40 w-64 rounded-2xl p-4 text-xs"
              >
                <div className="flex items-center justify-between">
                  <span className="font-semibold">Auto Schedule</span>
                  <span className="text-apple-secondary tabular-nums">
                    {autoDay ? `Day ${dayStart}–${nightStart}` : `Night ${nightStart}–${dayStart}`}
                  </span>
                </div>
                <div className="mt-3 grid grid-cols-2 gap-2.5">
                  <label className="space-y-1">
                    <span className="text-apple-secondary block text-[11px]">Light starts</span>
                    <input
                      type="time"
                      value={dayStart}
                      onChange={(e) => updateSchedule(e.target.value, nightStart)}
                      className="apple-subcard tabular-nums min-h-11 w-full rounded-lg px-2 text-xs"
                    />
                  </label>
                  <label className="space-y-1">
                    <span className="text-apple-secondary block text-[11px]">Dark starts</span>
                    <input
                      type="time"
                      value={nightStart}
                      onChange={(e) => updateSchedule(dayStart, e.target.value)}
                      className="apple-subcard tabular-nums min-h-11 w-full rounded-lg px-2 text-xs"
                    />
                  </label>
                </div>
                <button
                  type="button"
                  onClick={() => setShowSchedulePopover(false)}
                  className="apple-subcard apple-tap mt-3 min-h-11 w-full rounded-xl font-medium"
                >
                  Done
                </button>
              </div>
            )}
          </div>
        </div>
      </header>

      <main className="apple-main mx-auto max-w-5xl space-y-5 pt-5">
        {/* Status Banner */}
        {banner && (
          <div
            role="status"
            className="apple-card flex items-center justify-between gap-3 rounded-2xl px-4 py-3 text-sm"
          >
            <div className="flex items-center gap-2.5">
              <span
                className="h-2.5 w-2.5 shrink-0 rounded-full"
                style={{
                  backgroundColor: banner.ok ? 'var(--apple-green)' : 'var(--apple-red)',
                }}
              />
              <span>{banner.text}</span>
            </div>
            <button
              type="button"
              onClick={() => setBanner(null)}
              className="text-apple-secondary apple-tap min-h-11 min-w-11 px-2 text-xs font-medium"
            >
              Dismiss
            </button>
          </div>
        )}

        {/* Hero Printer Card */}
        <section className="apple-card rounded-[20px] p-5 sm:p-6">
          <div className="flex flex-col gap-4 sm:flex-row sm:items-center sm:justify-between">
            <div className="flex items-center gap-4">
              <div className="apple-subcard flex h-20 w-20 shrink-0 items-center justify-center rounded-2xl">
                <LaserPrinterIllustration className="h-12 w-12" />
              </div>
              <div className="min-w-0">
                <div className="flex flex-wrap items-center gap-2">
                  <h1 className="truncate text-xl font-semibold tracking-tight sm:text-2xl">
                    {heroTitle}
                  </h1>
                </div>
                <div className="mt-1.5 flex flex-wrap items-center gap-2 text-xs">
                  <span className="apple-subcard text-apple-secondary font-mono-apple tabular-nums rounded-full px-2.5 py-1 font-medium">
                    {driverBadge}
                  </span>
                  <span className="apple-subcard inline-flex items-center gap-1.5 rounded-full px-2.5 py-1 font-medium">
                    <span className="h-2 w-2 rounded-full" style={statusMeta.dotStyle} />
                    <span>{statusMeta.label}</span>
                  </span>
                </div>
              </div>
            </div>

            {primaryUsb && (
              <div className="text-apple-secondary font-mono-apple tabular-nums text-xs sm:text-right">
                <div>USB {primaryUsb.device.vendor_id}:{primaryUsb.device.product_id}</div>
                {primaryQueue?.name && <div>Queue: {primaryQueue.name}</div>}
              </div>
            )}
          </div>

          {/* 4 Tactile Action Buttons: 2x2 on mobile, 4x1 on tablet/desktop */}
          <div className="mt-5 grid grid-cols-2 gap-2.5 sm:grid-cols-4">
            <button
              type="button"
              disabled={busyAction !== null}
              onClick={() => {
                if (primaryQueue) {
                  runAction(
                    'test',
                    `/api/printers/${encodeURIComponent(primaryQueue.name)}/test`
                  );
                } else {
                  runAction('setup', '/api/actions/setup');
                }
              }}
              className="bg-apple-accent apple-tap inline-flex min-h-11 items-center justify-center gap-2 rounded-xl px-3.5 text-sm font-medium text-white hover:opacity-90 disabled:opacity-50"
            >
              <PrinterGlyph className="h-4 w-4 shrink-0" />
              <span>{primaryQueue ? 'Print Test Page' : 'Provision Printer'}</span>
            </button>

            <button
              type="button"
              disabled={busyAction !== null}
              onClick={() => runAction('purge', '/api/actions/purge')}
              className="apple-subcard apple-tap inline-flex min-h-11 items-center justify-center gap-2 rounded-xl px-3.5 text-sm font-medium hover:opacity-85 disabled:opacity-50"
            >
              <TrashGlyph className="h-4 w-4 shrink-0" />
              <span>Purge Stuck Jobs</span>
            </button>

            <button
              type="button"
              disabled={busyAction !== null}
              onClick={() => runAction('resync', '/api/actions/resync')}
              className="apple-subcard apple-tap inline-flex min-h-11 items-center justify-center gap-2 rounded-xl px-3.5 text-sm font-medium hover:opacity-85 disabled:opacity-50"
            >
              <RefreshGlyph
                className={`h-4 w-4 shrink-0 ${busyAction === 'resync' ? 'animate-spin' : ''}`}
              />
              <span>Sync AirPrint</span>
            </button>

            <button
              type="button"
              disabled={busyAction !== null}
              onClick={() => runDoctor(true)}
              className="apple-subcard apple-tap inline-flex min-h-11 items-center justify-center gap-2 rounded-xl px-3.5 text-sm font-medium hover:opacity-85 disabled:opacity-50"
            >
              <WrenchGlyph className="h-4 w-4 shrink-0" />
              <span>Auto-Fix Health</span>
            </button>
          </div>
        </section>

        {/* Doctor Output Drawer (shown on demand) */}
        {doctorChecks && (
          <section className="apple-card rounded-[20px] p-5">
            <div className="mb-3 flex items-center justify-between">
              <h2 className="text-sm font-semibold">System Health Diagnostics</h2>
              <button
                type="button"
                onClick={() => setDoctorChecks(null)}
                className="text-apple-accent apple-tap min-h-11 min-w-11 px-2 text-xs font-medium"
              >
                Close
              </button>
            </div>
            <div className="grid gap-2.5 sm:grid-cols-2">
              {doctorChecks.map((chk) => (
                <div key={chk.id} className="apple-subcard flex items-start gap-2.5 rounded-xl p-3">
                  <span
                    className="mt-1.5 h-2 w-2 shrink-0 rounded-full"
                    style={{
                      backgroundColor:
                        chk.status === 'pass'
                          ? 'var(--apple-green)'
                          : chk.status === 'warn'
                          ? 'var(--apple-amber)'
                          : 'var(--apple-red)',
                    }}
                  />
                  <div className="min-w-0 text-xs">
                    <div className="font-semibold">
                      {chk.name}
                      {chk.fixed && (
                        <span className="text-apple-green ml-1.5 font-semibold">· Fixed</span>
                      )}
                    </div>
                    <div className="text-apple-secondary mt-0.5 break-words">{chk.detail}</div>
                  </div>
                </div>
              ))}
            </div>
          </section>
        )}

        {/* Compact System Telemetry Strip: 1 col mobile, 2 col portrait iPad, 3 col desktop */}
        <section className="grid grid-cols-1 gap-4 md:grid-cols-2 lg:grid-cols-3">
          {/* Host Resources */}
          <div className="apple-card rounded-[20px] p-5">
            <h2 className="text-apple-secondary text-xs font-semibold uppercase tracking-wider">
              Host Resources
            </h2>
            <div className="tabular-nums mt-3 grid grid-cols-2 gap-3">
              <div>
                <div className="text-2xl font-semibold tracking-tight">
                  {snapshot ? `${snapshot.system.cpu_usage_pct.toFixed(1)}%` : '--'}
                </div>
                <div className="text-apple-secondary text-xs">
                  CPU · {snapshot?.system.arch ?? 'linux'}
                </div>
              </div>
              <div>
                <div className="text-2xl font-semibold tracking-tight">
                  {snapshot && snapshot.system.ram_total_mb > 0
                    ? `${snapshot.system.ram_used_mb} MB`
                    : '--'}
                </div>
                <div className="text-apple-secondary text-xs">
                  of {snapshot?.system.ram_total_mb ?? 0} MB RAM
                </div>
              </div>
            </div>
            <div className="text-apple-secondary tabular-nums mt-3 flex flex-wrap items-center justify-between gap-2 text-xs">
              <span>
                {snapshot && snapshot.system.process_rss_mb > 0
                  ? `${snapshot.system.process_rss_mb.toFixed(1)} MB PrintBridge RSS`
                  : 'PrintBridge RSS --'}
              </span>
              <span>
                {snapshot?.system.temperature_c != null
                  ? `${snapshot.system.temperature_c.toFixed(1)} °C`
                  : `Load ${snapshot?.system.load_avg.split(' ')[0] ?? '0.00'}`}
              </span>
            </div>
          </div>

          {/* Hardening Status */}
          <div className="apple-card rounded-[20px] p-5">
            <h2 className="text-apple-secondary text-xs font-semibold uppercase tracking-wider">
              Hardening Status
            </h2>
            <div className="mt-3 flex flex-wrap gap-1.5">
              {hardeningPills.map((pill) => (
                <span
                  key={pill.label}
                  className="apple-subcard inline-flex items-center gap-1.5 rounded-full px-2.5 py-1 text-xs font-medium"
                >
                  <CheckGlyph
                    className={`h-3.5 w-3.5 ${
                      pill.ok ? 'text-apple-green' : 'text-apple-secondary opacity-45'
                    }`}
                  />
                  <span className={pill.ok ? '' : 'text-apple-secondary'}>{pill.label}</span>
                </span>
              ))}
            </div>
          </div>

          {/* Network & Mesh */}
          <div className="apple-card rounded-[20px] p-5 md:col-span-2 lg:col-span-1">
            <h2 className="text-apple-secondary text-xs font-semibold uppercase tracking-wider">
              Network &amp; Mesh
            </h2>
            <dl className="mt-3 space-y-2 text-xs">
              <div className="flex items-center justify-between gap-3">
                <dt className="text-apple-secondary">LAN IP</dt>
                <dd className="font-mono-apple tabular-nums font-medium">
                  {snapshot?.network.primary_lan_ip ?? 'Not detected'}
                </dd>
              </div>
              <div className="flex items-center justify-between gap-3">
                <dt className="text-apple-secondary">Tailscale IP</dt>
                <dd className="font-mono-apple tabular-nums font-medium">
                  {snapshot?.network.tailscale_ip ?? 'Inactive'}
                </dd>
              </div>
              <div className="flex items-center justify-between gap-3">
                <dt className="text-apple-secondary">mDNS Service</dt>
                <dd className="font-mono-apple truncate font-medium">
                  {snapshot?.system.hostname ? `${snapshot.system.hostname}.local` : 'printbridge.local'}
                </dd>
              </div>
            </dl>
          </div>
        </section>

        {/* Print Queue & Jobs List */}
        <section className="apple-card rounded-[20px] p-5">
          <div className="flex items-center justify-between">
            <h2 className="text-base font-semibold tracking-tight">
              Print Queue &amp; Active Jobs
            </h2>
            <span className="apple-subcard text-apple-secondary tabular-nums rounded-full px-2.5 py-0.5 text-xs font-medium">
              {snapshot?.jobs.length ?? 0} active
            </span>
          </div>

          {!snapshot || snapshot.jobs.length === 0 ? (
            <p className="text-apple-secondary mt-3 text-sm">
              No active print jobs. Send a document from AirPrint, macOS, Windows, or Linux.
            </p>
          ) : (
            <>
              {/* Mobile Grouped Card List (< 640px) */}
              <div className="mt-3 space-y-2.5 sm:hidden">
                {snapshot.jobs.map((job) => (
                  <div
                    key={job.id}
                    className="apple-subcard flex items-center justify-between gap-3 rounded-2xl p-3.5"
                  >
                    <div className="min-w-0 space-y-1">
                      <div className="truncate text-sm font-medium">{job.title}</div>
                      <div className="text-apple-secondary font-mono-apple tabular-nums text-xs">
                        {job.id} · {formatBytes(job.size_bytes)}
                      </div>
                      <div className="text-apple-secondary text-xs">
                        {job.queue} · {job.user}
                      </div>
                    </div>
                    <button
                      type="button"
                      disabled={busyAction !== null}
                      onClick={() =>
                        runAction(
                          `cancel-${job.id}`,
                          `/api/jobs/${encodeURIComponent(job.id)}/cancel`
                        )
                      }
                      className="apple-card apple-tap text-apple-red min-h-11 min-w-11 shrink-0 rounded-xl px-3.5 text-xs font-semibold"
                    >
                      Cancel
                    </button>
                  </div>
                ))}
              </div>

              {/* Tablet & Desktop Table (>= 640px) */}
              <div className="mt-3 hidden overflow-x-auto sm:block">
                <table className="w-full border-collapse text-left text-sm">
                  <thead>
                    <tr className="text-apple-secondary border-b border-[var(--apple-border)] text-xs font-medium">
                      <th className="py-2.5 pr-4">Job ID</th>
                      <th className="py-2.5 pr-4">Document</th>
                      <th className="py-2.5 pr-4">Queue</th>
                      <th className="py-2.5 pr-4">Size</th>
                      <th className="py-2.5 pr-4">Submitted</th>
                      <th className="py-2.5 text-right">Action</th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-[var(--apple-border)]">
                    {snapshot.jobs.map((job) => (
                      <tr key={job.id}>
                        <th scope="row" className="font-mono-apple tabular-nums py-2.5 pr-4 text-xs font-medium">
                          {job.id}
                        </th>
                        <td className="py-2.5 pr-4 font-medium">{job.title}</td>
                        <td className="text-apple-secondary py-2.5 pr-4 text-xs">{job.queue}</td>
                        <td className="tabular-nums py-2.5 pr-4 text-xs">
                          {formatBytes(job.size_bytes)}
                        </td>
                        <td className="text-apple-secondary tabular-nums py-2.5 pr-4 text-xs">
                          {job.submitted_at}
                        </td>
                        <td className="py-2.5 text-right">
                          <button
                            type="button"
                            disabled={busyAction !== null}
                            onClick={() =>
                              runAction(
                                `cancel-${job.id}`,
                                `/api/jobs/${encodeURIComponent(job.id)}/cancel`
                              )
                            }
                            className="apple-subcard apple-tap text-apple-red min-h-11 rounded-xl px-3.5 text-xs font-semibold"
                          >
                            Cancel
                          </button>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </>
          )}
        </section>

        {/* Connect a Device (Apple Segmented Tab Card) */}
        <section className="apple-card rounded-[20px] p-5 sm:p-6">
          <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
            <h2 className="text-base font-semibold tracking-tight">Connect a Device</h2>
            <div
              role="tablist"
              aria-label="Client device onboarding"
              className="apple-segmented grid grid-cols-3 rounded-xl p-1"
            >
              {(
                [
                  { id: 'ios', label: 'iPhone & iPad' },
                  { id: 'macos', label: 'macOS' },
                  { id: 'winlinux', label: 'Windows / Linux' },
                ] as { id: OnboardingTab; label: string }[]
              ).map((t) => (
                <button
                  key={t.id}
                  ref={(el) => {
                    tabRefs.current[t.id] = el;
                  }}
                  id={`${tabBaseId}-${t.id}`}
                  type="button"
                  role="tab"
                  aria-selected={activeTab === t.id}
                  tabIndex={activeTab === t.id ? 0 : -1}
                  onClick={() => setActiveTab(t.id)}
                  onKeyDown={(e) => handleTabKeyDown(e, t.id)}
                  className={`apple-tap min-h-11 rounded-[9px] px-2.5 text-xs font-medium ${
                    activeTab === t.id ? '' : 'text-apple-secondary'
                  }`}
                >
                  {t.label}
                </button>
              ))}
            </div>
          </div>

          {/* iPhone & iPad */}
          <div
            role="tabpanel"
            aria-labelledby={`${tabBaseId}-ios`}
            hidden={activeTab !== 'ios'}
            className="mt-4 grid gap-4 md:grid-cols-2"
          >
            <div className="apple-subcard rounded-2xl p-4">
              <div className="text-sm font-semibold">3-Step AirPrint Setup</div>
              <ol className="text-apple-secondary mt-2.5 space-y-2 text-xs leading-relaxed">
                <li>1. Connect your iPhone or iPad to the same Wi-Fi network as PrintBridge.</li>
                <li>2. Open any photo, PDF, or Safari page and tap <strong>Share → Print</strong>.</li>
                <li>
                  3. Select <strong>{heroTitle}</strong>—no driver or app required.
                </li>
              </ol>
            </div>
            <div className="apple-subcard rounded-2xl p-4">
              <div className="text-sm font-semibold">AirPrint Checklist</div>
              <ul className="text-apple-secondary mt-2.5 space-y-1.5 text-xs leading-relaxed">
                <li>• Same Wi-Fi band / subnet with AP client isolation disabled.</li>
                <li>• Disable Tailscale or full-tunnel VPN on iOS while printing over local LAN.</li>
                <li>• Allow <strong>Local Network</strong> permission in iOS Settings → Privacy.</li>
                {anyManualDuplex && (
                  <li>• Manual duplex (Duplex=F): print odd pages first, then reload for even pages.</li>
                )}
              </ul>
            </div>
          </div>

          {/* macOS */}
          <div
            role="tabpanel"
            aria-labelledby={`${tabBaseId}-macos`}
            hidden={activeTab !== 'macos'}
            className="mt-4 space-y-3"
          >
            <div className="apple-subcard rounded-2xl p-4 text-xs">
              <div className="font-semibold">Local AirPrint (System Settings)</div>
              <p className="text-apple-secondary mt-1">
                Open <strong>System Settings → Printers &amp; Scanners → Add Printer</strong> and
                choose the Bonjour/AirPrint entry automatically.
              </p>
            </div>
            {primaryOnboarding?.macos_tailscale_cmd && (
              <CommandCopyPill
                label="Remote / Tailscale IPP (Terminal)"
                command={primaryOnboarding.macos_tailscale_cmd}
                copied={copiedKey === 'mac-ts'}
                onCopy={() => copyCommand('mac-ts', primaryOnboarding.macos_tailscale_cmd!)}
              />
            )}
            {primaryOnboarding?.macos_local_cmd && (
              <CommandCopyPill
                label="Direct LAN IPP (Terminal)"
                command={primaryOnboarding.macos_local_cmd}
                copied={copiedKey === 'mac-lan'}
                onCopy={() => copyCommand('mac-lan', primaryOnboarding.macos_local_cmd!)}
              />
            )}
          </div>

          {/* Windows / Linux */}
          <div
            role="tabpanel"
            aria-labelledby={`${tabBaseId}-winlinux`}
            hidden={activeTab !== 'winlinux'}
            className="mt-4 space-y-3"
          >
            {!primaryOnboarding ? (
              <p className="text-apple-secondary text-sm">
                Provision a printer queue to generate copy-pasteable IPP onboarding commands.
              </p>
            ) : (
              <>
                {primaryOnboarding.windows_local_cmd && (
                  <CommandCopyPill
                    label="Windows PowerShell (LAN)"
                    command={primaryOnboarding.windows_local_cmd}
                    copied={copiedKey === 'win-lan'}
                    onCopy={() => copyCommand('win-lan', primaryOnboarding.windows_local_cmd!)}
                  />
                )}
                {primaryOnboarding.windows_tailscale_cmd && (
                  <CommandCopyPill
                    label="Windows PowerShell (Tailscale)"
                    command={primaryOnboarding.windows_tailscale_cmd}
                    copied={copiedKey === 'win-ts'}
                    onCopy={() =>
                      copyCommand('win-ts', primaryOnboarding.windows_tailscale_cmd!)
                    }
                  />
                )}
                {primaryOnboarding.linux_tailscale_cmd && (
                  <CommandCopyPill
                    label="Linux CUPS (Tailscale)"
                    command={primaryOnboarding.linux_tailscale_cmd}
                    copied={copiedKey === 'lin-ts'}
                    onCopy={() => copyCommand('lin-ts', primaryOnboarding.linux_tailscale_cmd!)}
                  />
                )}
              </>
            )}
          </div>
        </section>
      </main>
    </div>
  );
}

function CommandCopyPill({
  label,
  command,
  copied,
  onCopy,
}: {
  label: string;
  command: string;
  copied: boolean;
  onCopy: () => void;
}) {
  return (
    <div className="apple-subcard rounded-2xl p-3.5">
      <div className="text-apple-secondary mb-2 text-xs font-medium">{label}</div>
      <div className="apple-card flex items-center justify-between gap-2 rounded-xl px-3 py-1.5">
        <code className="font-mono-apple min-w-0 flex-1 overflow-x-auto whitespace-nowrap text-xs">
          {command}
        </code>
        <button
          type="button"
          onClick={onCopy}
          aria-label={`Copy ${label} command`}
          className="apple-subcard apple-tap inline-flex min-h-11 min-w-11 shrink-0 items-center justify-center gap-1.5 rounded-xl px-3 text-xs font-medium"
        >
          {copied ? (
            <>
              <CheckGlyph className="text-apple-green h-4 w-4" />
              <span className="text-apple-green">Copied</span>
            </>
          ) : (
            <>
              <CopyGlyph className="h-4 w-4" />
              <span>Copy</span>
            </>
          )}
        </button>
      </div>
    </div>
  );
}

export default App;
