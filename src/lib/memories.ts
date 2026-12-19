export interface Shot {
  key: string;
  path: string;
  folder: string;
  at: string;
  note: string;
  favorite: boolean;
}
export interface Session {
  id: number;
  game: string;
  at: string;
  end: string;
  seconds: number;
  note: string;
  source: string;
}
export interface EventItem {
  at: string;
  type: string;
  title: string;
  game?: string;
  detail?: string;
  rating?: number;
  shot?: Shot;
  session?: Session;
}
export interface HistoryData {
  games: { id: string; name: string; removed: number; genres?: string }[];
  sessions: Session[];
  days: { day: string; game: string; seconds: number; count: number; longest: number; last: string | null }[];
  events: EventItem[];
}
export function dateKey(time: string) {
  const d = new Date(time);
  return [
    d.getFullYear(),
    String(d.getMonth() + 1).padStart(2, "0"),
    String(d.getDate()).padStart(2, "0"),
  ].join("-");
}
export function duration(sec: number) {
  const h = Math.floor(sec / 3600),
    m = Math.floor((sec % 3600) / 60);
  return (h ? h + " 小时 " : "") + (m ? m + " 分钟" : !h ? Math.floor(sec) + " 秒" : "");
}
export function annual(data: HistoryData, year: number, shots: Shot[]) {
  const months = Array<number>(12).fill(0),
    games = new Map<string, number>(),
    genres = new Map<string, number>();
  const dates = new Set<string>();
  let seconds = 0,
    count = 0,
    longest = 0,
    latest = "";
  for (const d of data.days) {
    if (!d.day.startsWith(year + "-")) continue;
    months[Number(d.day.slice(5, 7)) - 1] += d.seconds;
    games.set(d.game, (games.get(d.game) || 0) + d.seconds);
    dates.add(d.day);
    seconds += d.seconds;
    count += d.count;
    longest = Math.max(longest, d.longest);
    if (d.last) {
      const time = new Date(d.last).toTimeString().slice(0, 5);
      if (time > latest) latest = time;
    }
  }
  const lookup = new Map(data.games.map((g) => [g.id, g]));
  const top = [...games]
    .sort((a, b) => b[1] - a[1])
    .map(([id, seconds]) => {
      const game = lookup.get(id);
      try {
        const tags: unknown = JSON.parse(game?.genres || "[]");
        if (Array.isArray(tags)) for (const tag of tags) genres.set(tag, (genres.get(tag) || 0) + seconds);
      } catch {
        /* 旧条目没有类型 */
      }
      return { name: game?.name || "已移除的游戏", seconds };
    });
  let streak = 0,
    run = 0,
    prev = 0;
  for (const day of [...dates].sort()) {
    const t = Date.parse(day);
    run = t - prev === 86400000 ? run + 1 : 1;
    prev = t;
    streak = Math.max(run, streak);
  }
  const events = data.events.filter((e) => new Date(e.at).getFullYear() === year);
  const photos = shots.filter((s) => new Date(s.at).getFullYear() === year);
  return {
    seconds,
    count,
    longest,
    latest,
    months,
    top,
    days: dates.size,
    streak,
    photos,
    genre: [...genres].sort((a, b) => b[1] - a[1])[0]?.[0],
    completed: new Set(events.filter((e) => e.type === "通关").map((e) => e.game)).size,
    achievements: events.filter((e) => e.type === "成就").length,
    reviews: events.filter((e) => e.type === "手账" && e.detail),
  };
}
