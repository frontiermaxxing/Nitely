/** The goal a `goal:<n>` token names (`http://127.0.0.1:7423/g/27` opens one), or null for anything else. */
export function goalIdOf(token: string | null): number | null {
  const m = token?.match(/^goal:(\d+)$/i);
  return m ? Number(m[1]) : null;
}

/** The goal a project's URL hash asks for (`#project/APP?goal=27`), or null. */
export function goalInQuery(query: string): number | null {
  return goalIdOf(`goal:${new URLSearchParams(query).get("goal") ?? ""}`);
}

/** The web link to a goal, as `links::goal_url` (crates/nitely-core/src/links.rs) writes it. */
export function goalUrl(id: number): string {
  return `http://127.0.0.1:7423/g/${id}`;
}
