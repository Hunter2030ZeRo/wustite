// Load the original app and youtubei.js. Only the remote search response and
// background yt-dlp lookup are replaced. Never request music during tests.
const [entry] = Bun.argv.splice(2);
const id = "abcdefghijk";
const watchEndpoint = {
  videoId: id,
  watchEndpointMusicSupportedConfigs: {
    watchEndpointMusicConfig: { musicVideoType: "MUSIC_VIDEO_TYPE_ATV" },
  },
};
const column = (run) => ({
  musicResponsiveListItemFlexColumnRenderer: { text: { runs: [run] } },
});
const row = {
  musicResponsiveListItemRenderer: {
    playlistItemData: { videoId: id },
    flexColumns: [
      column({ text: "WusRT song", navigationEndpoint: { watchEndpoint } }),
      column({ text: "3:01" }),
    ],
  },
};
const section = {
  musicShelfRenderer: { title: { simpleText: "Songs" }, contents: [row] },
};
const tabRenderer = {
  selected: true,
  content: { sectionListRenderer: { contents: [section] } },
};
const data = {
  contents: { tabbedSearchResultsRenderer: { tabs: [{ tabRenderer }] } },
};
globalThis.fetch = async (input, init) => {
  if (
    input.method !== "POST" ||
    !input.url.includes("/search?") ||
    JSON.parse(init.body).query !== "fixture"
  )
    throw Error("unexpected network request");
  return new Response(JSON.stringify(data), {
    status: 200,
    headers: { "content-type": "application/json" },
  });
};
Bun.spawn = () => {
  throw Error("preloading disabled in test");
};
Bun.argv.push("fixture");
await import(entry);
