const { MPVPlayer } = await import(WusRT.argv[2]);
const player = new MPVPlayer(["--ao=null", "--no-ytdl"]);
const states = [];
player.onChange = () => states.push(player.status.state);
await player.load({ url: WusRT.argv[3] });
const until = Date.now() + 8000;
while (!["ended", "error"].includes(player.status.state) && Date.now() < until)
  await new Promise((resolve) => setTimeout(resolve, 20));
await player.close();
if (!states.includes("playing") || !states.includes("ended"))
  throw Error(JSON.stringify(states));
