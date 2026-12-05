// The entry of the skin: `index.html` loads the build of this file, `skin.js`.
import { mountSkin } from "@bot-swarm/skin-sdk";
import { RpgIslands } from "./RpgIslands.js";

const app = document.getElementById("app");
if (app) mountSkin(app, <RpgIslands />);
