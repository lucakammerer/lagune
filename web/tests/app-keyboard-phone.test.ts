// Every main task with the keyboard alone, in a narrow window. In Chrome.

import { PHONE } from "./chrome.ts";
import { keyboard, testAll } from "./tasks.ts";

testAll("phone, keyboard", PHONE, keyboard);
