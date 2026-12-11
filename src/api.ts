import { invoke } from "@tauri-apps/api/core";

export type Status = {
  clientConnected: boolean;
  phase: string | null;
  linked: boolean;
  account: string | null;
  accountError: string | null;
  link: { userCode: string; verifyUrl: string } | null;
  linkError: string | null;
  uploadError: string | null;
  pending: number;
  lastCaptureAt: number | null;
};

export type Settings = {
  serverUrl: string;
  uploadAllGames: boolean;
  lockfile: string | null;
  autostartInitialized: boolean;
  closeHintShown: boolean;
};

export type Game = {
  gameId: number;
  queueId: number | null;
  gameType: string | null;
  gameCreation: number | null;
  duration: number | null;
  capturedAt: number;
  kinds: string[];
  state: "uploaded" | "pending" | "rejected" | "skipped";
  lastError: string | null;
};

export const api = {
  status: () => invoke<Status>("get_status"),
  settings: () => invoke<Settings>("get_settings"),
  games: () => invoke<Game[]>("list_games"),
  saveSettings: (settings: Settings) => invoke("save_settings", { settings }),
  startLink: () => invoke("start_link"),
  cancelLink: () => invoke("cancel_link"),
  signOut: () => invoke("sign_out"),
  retryUploads: () => invoke("retry_uploads"),
  openMatches: () => invoke("open_matches_page"),
  openData: () => invoke("open_data_folder"),
  openLogs: () => invoke("open_log_folder"),
  autostart: () => invoke<boolean>("get_autostart"),
  setAutostart: (enabled: boolean) => invoke("set_autostart", { enabled }),
  quit: () => invoke("quit_app"),
};

const QUEUE: Record<number, string> = {
  0: "내전",
  400: "일반",
  420: "솔로랭크",
  430: "일반",
  440: "자유랭크",
  450: "칼바람",
  480: "빠른 대전",
  490: "빠른 대전",
  900: "URF",
  1700: "아레나",
};

export function queueLabel(g: Pick<Game, "queueId" | "gameType">) {
  if (g.gameType === "CUSTOM_GAME" || g.queueId === 0) return "내전";
  return (g.queueId !== null && QUEUE[g.queueId]) || "기타";
}

export const PHASE: Record<string, string> = {
  None: "대기",
  Lobby: "로비",
  Matchmaking: "매칭 중",
  ReadyCheck: "수락 대기",
  ChampSelect: "챔피언 선택",
  GameStart: "게임 시작",
  InProgress: "게임 중",
  Reconnect: "재접속 대기",
  WaitingForStats: "결과 기다리는 중",
  PreEndOfGame: "게임 종료",
  EndOfGame: "결과 화면",
};
