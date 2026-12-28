// Every main task with a finger, on a phone. In Chrome.

import { PHONE } from "./chrome.ts";
import { mouse, testAll } from "./tasks.ts";

testAll("phone, finger", PHONE, mouse);
