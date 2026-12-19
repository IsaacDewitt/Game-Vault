import { it, expect } from "vitest";
import { annual } from "./memories";
it("按本地年汇总，跨闰日连续，重复日期只算一次", () => {
  const days = ["2023-12-31", "2024-02-28", "2024-02-29", "2024-02-29", "2024-03-01"].map((day) => ({
    day,
    game: "a",
    seconds: 1200,
    count: 1,
    longest: 1200,
    last: null,
  }));
  const report = annual(
    { days, games: [{ id: "a", name: "A", genres: '["动作"]', removed: 0 }], sessions: [], events: [] },
    2024,
    [],
  );
  expect(report).toMatchObject({ seconds: 4800, days: 3, streak: 3, genre: "动作", count: 4 });
  expect(report.months[1]).toBe(3600);
  expect(report.top[0].seconds).toBe(4800);
});
