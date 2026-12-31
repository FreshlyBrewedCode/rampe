# 0005 · Changes can be set aside

2026-12-31 · accepted. Goes on from [0004](0004-a-release-can-be-a-branch.md), and changes one rule of [0003](0003-projects-are-git-checkouts.md): changes that weren't sent no longer keep new commits out.

## Context

After the first day with releases that open as a branch: agents go on in the same branch, so the next release goes into the folder that the last one was tried in. Nearly always something is changed there. Somebody has moved things around to see how they feel, or the editor has rewritten a file by itself. The page then said "send first", and there was no other way out. So a person had to send what nobody needs, or couldn't look at what was new. Nothing in Rampe could throw changes away.

## Decision

1. **What is in the folder never keeps a newer release out.** Its main button works. If there are changes that weren't sent, Rampe sets them aside first, says so before the press, and opens the release at exactly its commit.
2. **Set aside means kept, in git, on this computer.** All changes that git doesn't ignore become one commit in the clone, under a name of Rampe's own (`refs/rampe/aside/…`), that no branch has and that is never pushed by itself. The folder is then as if nobody had changed anything.
3. **They can be brought back** into the folder as changes that weren't sent, also after newer commits came in. If they don't fit any more, nothing is touched and the page says which files. Then they can still be **sent as they are**, to a side branch of their own, for whoever works on the branch.
4. **Changes can be discarded**, all or single files. That is the same step with another promise: they are gone from the page, there is an *Undo*, and after 14 days Rampe forgets them. So it needs no question first.
5. **The program has to be closed for all of that**, as for new commits. It has the older files in memory and would write them back.
6. **Nothing that was set aside is lost quietly.** Removing the folder or the project lists it with everything else that is nowhere else, and needs the same yes.

## Why not a second folder for each release

That was the other idea. A new folder starts without everything that git ignores, so the first opening takes as long as the very first one, each time. It takes the disk space again. And the changes would stay behind in a folder that nobody opens any more, which is how it was before projects. It has one advantage: two states can be open side by side, also while the program is running. If somebody misses that, a second folder can be added for that purpose.

## Consequences

- Only the clone and the window change. Nothing about records, signatures or the wire does, so the build server and whoever publishes need no update.
- What was set aside is in one clone only. Whoever loses the computer loses it, as with every change that wasn't sent.
- An older Rampe on the same store doesn't know about it and ignores it. It loses nothing, with one exception: its `project remove` takes the clone away without naming what is set aside in it.
