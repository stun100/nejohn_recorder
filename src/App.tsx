import { listen } from "@tauri-apps/api/event";
import { type ReactNode, useCallback, useEffect, useState } from "react";
import { api, type Game, PHASE, queueLabel, type Settings, type Status } from "./api";

export function App() {
  const [status, setStatus] = useState<Status | null>(null);
  const [games, setGames] = useState<Game[]>([]);
  const [tab, setTab] = useState<"games" | "settings">("games");

  const refresh = useCallback(async () => {
    const [s, g] = await Promise.all([api.status(), api.games()]);
    setStatus(s);
    setGames(g);
  }, []);

  useEffect(() => {
    refresh();
    const off = listen("changed", () => refresh());
    return () => {
      off.then((f) => f());
    };
  }, [refresh]);

  if (!status) return null;
  return (
    <div className="flex h-screen flex-col">
      <header className="flex items-center gap-2 border-b border-border px-4 py-3">
        <h1 className="text-base font-bold">
          <span className="text-primary">DDR</span>.gg 경기 기록기
        </h1>
        <nav className="ml-auto flex gap-1">
          <TabButton active={tab === "games"} onClick={() => setTab("games")}>
            경기
          </TabButton>
          <TabButton active={tab === "settings"} onClick={() => setTab("settings")}>
            설정
          </TabButton>
          <button
            type="button"
            title="앱을 완전히 종료합니다. 종료하면 경기를 기록하지 않습니다."
            onClick={() => api.quit()}
            className="rounded-full px-3 py-1 text-sm font-semibold text-muted-foreground hover:bg-destructive/20 hover:text-destructive"
          >
            종료
          </button>
        </nav>
      </header>
      <main className="flex flex-1 flex-col gap-3 overflow-y-auto p-4">
        <StatusCard status={status} />
        {tab === "games" ? (
          <GameList games={games} status={status} />
        ) : (
          <SettingsView onSaved={refresh} />
        )}
      </main>
      <footer className="border-t border-border px-4 py-2 text-center text-xs text-muted-foreground">
        창을 닫아도 트레이에서 계속 기록합니다. 완전히 끄려면 <b className="text-foreground">종료</b>를 누르세요.
      </footer>
    </div>
  );
}

function TabButton({
  active,
  onClick,
  children,
}: {
  active: boolean;
  onClick: () => void;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      className={`rounded-full px-3 py-1 text-sm font-semibold ${
        active ? "bg-primary text-white" : "bg-secondary text-muted-foreground"
      }`}
    >
      {children}
    </button>
  );
}

function Dot({ tone }: { tone: "ok" | "wait" | "bad" }) {
  const color = { ok: "bg-success", wait: "bg-muted-foreground", bad: "bg-destructive" }[tone];
  return <span className={`inline-block size-2 flex-none rounded-full ${color}`} />;
}

function StatusCard({ status }: { status: Status }) {
  const [busy, setBusy] = useState(false);
  const connect = async () => {
    setBusy(true);
    try {
      await api.startLink();
    } catch {
      // shown through status.linkError
    } finally {
      setBusy(false);
    }
  };
  return (
    <section className="flex flex-col gap-2.5 rounded-lg bg-card p-3">
      <div className="flex items-center gap-2">
        <Dot tone={status.clientConnected ? "ok" : "wait"} />
        <span className="font-semibold">리그 오브 레전드</span>
        <span className="ml-auto text-muted-foreground">
          {status.clientConnected
            ? (status.phase && PHASE[status.phase]) || status.phase || "연결됨"
            : "클라이언트를 기다리는 중"}
        </span>
      </div>
      <div className="flex items-center gap-2">
        <Dot tone={status.linked ? (status.accountError ? "bad" : "ok") : "bad"} />
        <span className="font-semibold">DDR.gg</span>
        <span className="ml-auto truncate text-muted-foreground">
          {status.linked ? (status.account ?? "연결됨") : "연결 안 됨"}
        </span>
      </div>
      {status.accountError && <p className="text-sm text-destructive">{status.accountError}</p>}
      {status.uploadError && (
        <p className="text-sm text-warning">업로드 실패: {status.uploadError} (자동으로 다시 시도합니다)</p>
      )}
      {!status.linked && !status.link && (
        <button
          type="button"
          disabled={busy}
          onClick={connect}
          className="mt-1 rounded-md bg-primary py-2 font-semibold text-white"
        >
          DDR.gg 연결
        </button>
      )}
      {status.link && (
        <div className="mt-1 flex flex-col gap-2 rounded-md bg-muted p-3 text-center">
          <p className="text-sm text-muted-foreground">
            브라우저에서 아래 코드를 확인하고 <b className="text-foreground">연결</b>을 누르세요.
          </p>
          <p className="font-mono text-2xl font-bold tracking-widest">{status.link.userCode}</p>
          <div className="flex justify-center gap-2 text-sm">
            <button type="button" className="text-primary" onClick={connect}>
              브라우저 다시 열기
            </button>
            <span className="text-border">|</span>
            <button type="button" className="text-muted-foreground" onClick={() => api.cancelLink()}>
              취소
            </button>
          </div>
        </div>
      )}
      {status.linkError && <p className="text-sm text-destructive">{status.linkError}</p>}
    </section>
  );
}

const STATE: Record<Game["state"], { label: string; className: string }> = {
  uploaded: { label: "업로드됨", className: "text-success" },
  pending: { label: "대기 중", className: "text-warning" },
  rejected: { label: "거부됨", className: "text-destructive" },
  skipped: { label: "올리지 않음", className: "text-muted-foreground" },
};

function when(ms: number) {
  const d = new Date(ms);
  return `${d.getMonth() + 1}월 ${d.getDate()}일 ${String(d.getHours()).padStart(2, "0")}:${String(
    d.getMinutes(),
  ).padStart(2, "0")}`;
}

function GameList({ games, status }: { games: Game[]; status: Status }) {
  const failed = games.some((g) => g.state === "rejected") || status.pending > 0;
  return (
    <section className="flex flex-col gap-2">
      <div className="flex items-center gap-2">
        <h2 className="font-bold">저장된 경기</h2>
        {failed && (
          <button type="button" className="text-sm text-primary" onClick={() => api.retryUploads()}>
            지금 다시 올리기
          </button>
        )}
        <button type="button" className="ml-auto text-sm text-primary" onClick={() => api.openMatches()}>
          DDR.gg에서 보기 ↗
        </button>
      </div>
      {games.length === 0 ? (
        <p className="rounded-lg bg-card p-4 text-center text-muted-foreground">
          아직 저장된 경기가 없습니다.
          <br />
          클라이언트가 켜져 있으면 최근 경기를 자동으로 가져옵니다.
        </p>
      ) : (
        <ul className="flex flex-col gap-1.5">
          {games.map((g) => {
            const st = STATE[g.state];
            return (
              <li key={g.gameId} className="flex items-center gap-3 rounded-lg bg-card px-3 py-2">
                <span
                  className={`w-16 flex-none rounded-full px-2 py-0.5 text-center text-xs font-semibold ${
                    queueLabel(g) === "내전" ? "bg-primary/20 text-primary" : "bg-secondary text-muted-foreground"
                  }`}
                >
                  {queueLabel(g)}
                </span>
                <div className="min-w-0 flex-1">
                  <p className="truncate">{when(g.gameCreation ?? g.capturedAt)}</p>
                  <p className="truncate text-xs text-muted-foreground">
                    {g.duration !== null && `${Math.floor(g.duration / 60)}분 · `}
                    {g.kinds.includes("history") ? "전적" : "결과 화면"} · #{g.gameId}
                  </p>
                </div>
                <span className={`flex-none text-sm font-semibold ${st.className}`} title={g.lastError ?? undefined}>
                  {st.label}
                </span>
              </li>
            );
          })}
        </ul>
      )}
    </section>
  );
}

function SettingsView({ onSaved }: { onSaved: () => void }) {
  const [settings, setSettings] = useState<Settings | null>(null);
  const [autostart, setAutostart] = useState(false);
  const [saved, setSaved] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    api.settings().then(setSettings);
    api.autostart().then(setAutostart);
  }, []);

  if (!settings) return null;
  const save = async (next: Settings) => {
    setSettings(next);
    setError(null);
    try {
      await api.saveSettings(next);
      setSaved(true);
      setTimeout(() => setSaved(false), 1500);
      onSaved();
    } catch (e) {
      setError(String(e));
    }
  };

  return (
    <section className="flex flex-col gap-3">
      <div className="flex flex-col gap-3 rounded-lg bg-card p-3">
        <Toggle
          label="로그인할 때 자동 실행"
          checked={autostart}
          onChange={async (v) => {
            await api.setAutostart(v);
            setAutostart(await api.autostart());
          }}
        />
        <Toggle
          label="모든 게임 올리기"
          hint="끄면 내전(사용자 설정 게임)만 올립니다."
          checked={settings.uploadAllGames}
          onChange={(v) => save({ ...settings, uploadAllGames: v })}
        />
      </div>
      <form
        className="flex flex-col gap-3 rounded-lg bg-card p-3"
        onSubmit={(e) => {
          e.preventDefault();
          save(settings);
        }}
      >
        <Field label="DDR.gg 주소" hint="바꾸면 다시 연결해야 합니다.">
          <input
            className="w-full rounded-md border border-border bg-muted px-2 py-1.5"
            value={settings.serverUrl}
            onChange={(e) => setSettings({ ...settings, serverUrl: e.target.value })}
          />
        </Field>
        <Field label="lockfile 경로 (선택)" hint="클라이언트를 찾지 못할 때만 입력하세요.">
          <input
            className="w-full rounded-md border border-border bg-muted px-2 py-1.5"
            placeholder="C:\Riot Games\League of Legends\lockfile"
            value={settings.lockfile ?? ""}
            onChange={(e) => setSettings({ ...settings, lockfile: e.target.value || null })}
          />
        </Field>
        <div className="flex items-center gap-3">
          <button type="submit" className="rounded-md bg-primary px-4 py-1.5 font-semibold text-white">
            저장
          </button>
          {saved && <span className="text-sm text-success">저장했습니다.</span>}
          {error && <span className="text-sm text-destructive">{error}</span>}
        </div>
      </form>
      <div className="flex flex-wrap gap-2 text-sm">
        <SmallButton onClick={() => api.openData()}>데이터 폴더 열기</SmallButton>
        <SmallButton onClick={() => api.openLogs()}>로그 폴더 열기</SmallButton>
        <SmallButton onClick={() => api.signOut().then(onSaved)}>DDR.gg 연결 해제</SmallButton>
      </div>
    </section>
  );
}

function Field({ label, hint, children }: { label: string; hint?: string; children: ReactNode }) {
  return (
    <label className="flex flex-col gap-1">
      <span className="font-semibold">{label}</span>
      {children}
      {hint && <span className="text-xs text-muted-foreground">{hint}</span>}
    </label>
  );
}

function Toggle({
  label,
  hint,
  checked,
  onChange,
}: {
  label: string;
  hint?: string;
  checked: boolean;
  onChange: (v: boolean) => void;
}) {
  return (
    <label className="flex items-center gap-3">
      <span className="flex-1">
        <span className="block font-semibold">{label}</span>
        {hint && <span className="block text-xs text-muted-foreground">{hint}</span>}
      </span>
      <input
        type="checkbox"
        className="size-4 accent-[#5383e8]"
        checked={checked}
        onChange={(e) => onChange(e.target.checked)}
      />
    </label>
  );
}

function SmallButton({ onClick, children }: { onClick: () => void; children: ReactNode }) {
  return (
    <button type="button" onClick={onClick} className="rounded-md bg-secondary px-3 py-1.5">
      {children}
    </button>
  );
}
