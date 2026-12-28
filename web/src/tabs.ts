// The tabs above the work surface. Each one is a place in the app, and all of them are still there
// after a reload.

export interface Tab {
  /** Its number for the browser history, which goes back to the tab in which something was open. */
  key: number;
  address: string;
  /** Nothing until it was shown. */
  name: string;
}

export class Tabs {
  all: Tab[] = [];
  /** The one that is shown. */
  on: Tab;
  readonly #home: string;

  /** What `toString` gave, or anything else, which then counts as nothing. */
  constructor(home: string, saved: string | null = null) {
    this.#home = home;
    let on = 0;
    try {
      const { tabs, shown } = Object(JSON.parse(saved ?? "null"));
      for (const { address, name } of Array.isArray(tabs) ? tabs.map(Object) : []) {
        if (typeof address === "string" && typeof name === "string") this.add(address, name);
      }
      if (Number.isSafeInteger(shown)) on = shown;
    } catch {
      // Somebody has changed it by hand.
    }
    this.on = this.all[on] ?? this.all[0] ?? this.add(home);
  }

  toString(): string {
    const tabs = this.all.map(({ address, name }) => ({ address, name }));
    return JSON.stringify({ tabs, shown: this.all.indexOf(this.on) });
  }

  open(address = this.#home): Tab {
    this.on = this.add(address);
    return this.on;
  }

  /** Shows the next one if it was shown. There is always at least one. */
  close(tab: Tab): void {
    const index = this.all.indexOf(tab);
    if (index < 0) return;
    this.all.splice(index, 1);
    if (this.on !== tab) return;
    this.on = this.all[index] ?? this.all[index - 1] ?? this.add(this.#home);
  }

  closeOthers(tab: Tab): void {
    this.all = [tab];
    this.on = tab;
  }

  /** By so many places to the right, or to the left if it is less than nothing. */
  move(tab: Tab, by: number): void {
    const index = this.all.indexOf(tab);
    const to = Math.max(0, Math.min(this.all.length - 1, index + by));
    if (index < 0) return;
    this.all.splice(index, 1);
    this.all.splice(to, 0, tab);
  }

  /** Behind the one that is shown. */
  add(address: string, name = ""): Tab {
    const tab = { key: 1 + Math.max(0, ...this.all.map(({ key }) => key)), address, name };
    this.all.push(tab);
    return tab;
  }
}
