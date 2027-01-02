# Design Principles

Status: **approved by the owner, 2026-12-23.** This is the specification for each screen, skin and
shared component. "One context, no interruptions" in the [UX rules](ux-rules.md) wins over this
document. [Order of work](#order-of-work) says what is built.

## The idea

> **You lead a crew.**
> Each Bot is a person on your crew, with a name, a face, a job and a memory. You talk to them,
> they do the work, and you decide.

Other agent apps are built around a list of chat sessions. Bot Swarm is built around **who does the
work**. The crew helps with work, home and fun: a Developer, a Travel planner, a Money helper, a
Film guide.

Everybody knows how to work with people: choose the right person, tell them what you need, answer
their questions. The app uses this knowledge, so it needs no tutorial. When a screen is not clear,
ask: *how would this work with a good human assistant?*

Each screen must answer three questions in five seconds:

1. **Who am I with?** The face and the name.
2. **What about?** A Project, or anything.
3. **What do they need from me?** One clear action, or nothing.

When two solutions compete, choose the one that a new user understands without help. Then the one
with fewer steps. Then the one that shows less.

## 1. The Bot comes first

- **A Bot is one person everywhere.** The same face, name and memory in each Project. A Bot never
  shows as a setting of a chat ("Bot: Developer ⌄").
- **The crew is always visible.** Each Bot is one row on the left: face, name, and what they do now
  in plain words. The user sets the order, and activity does not change it, so each person stays
  where the user expects them.
- **All work has a name on it.** "Developer checks the invoices", never "Task running". A question, a
  result and an error also come from a person.
- **Teamwork is visible.** When one Bot asks another, the conversation shows it: "Crewmate asked
  Travel planner". The user can open that work with one click.
- **Different opinions are useful.** When two Bots disagree, show both views side by side, with
  names. The user decides.
- **Honest people.** A Bot is a person in the interface, not a pretend human. No false typing, no
  invented feelings, no guilt. A Bot says "I don't know" and "I can't open that".

## 2. Two doors, one room

The user thinks in two ways, and both are equal.

| Door | The user thinks | They open | They choose next |
| --- | --- | --- | --- |
| **Bot** | "I want to ask Developer" | The Bot | What about: **General**, or one of the Bot's Projects |
| **Project** | "I want to work on Acme Billing" | The Project and its Bots | Whom to talk to: **Everyone**, or one person |

- **Both doors open the same room.** Developer → Acme Billing and Acme Billing → Developer show the
  same topics. The user can never pick the wrong door.
- **The Project gives a topic its context.** In an Acme Billing topic, the Bot knows that you talk about
  Acme Billing, and has the information about it. The user does not explain it again.
- **General** is for topics that belong to no Project. The user can ask about anything there.
- **Everyone** is the group topic of a Project. One Bot answers, the one whose job fits best. Others
  speak only when they have something different to say. `@Name` asks one person.
- **A Project is a subject.** It can be a product, a flat, a trip or film nights. It has files, topics,
  and the Bots that work on it. A Bot can work on many Projects.
- **"Team" is only a word** for the Bots that work on the same Project. It is not a thing in the app:
  there is no team to create, name, open or set up, and no team id.
- **What a Bot may do is set on the Bot,** not on the Project. The user finds it in one place, the Bot
  profile.

## 3. Topics: many conversations with one person

People talk with the same person about many things at the same time. Each of these is a **topic** (a
session in the Core): "Tax rounding", "Payment upgrade". A topic has one Bot (or Everyone) and one
Project (or none, then it is **General**).

**On the left, topics are one flat list under their Bot.** Projects do not make another level.

```
Developer                    ⌄
   AB  Tax rounding       ●  ⌄
   AB  Payment upgrade
   AB  Invoice design
   BL  Beta Launch     2     ›     (one line: 2 topics)
   ○   Plan my week                (General)
```

- **Each row has a mark.** Under a Bot, the mark is the Project. Under a Project, the mark is the face
  of the Bot.
- **The mark of a Project is its icon.** The user picks it once, and it shows everywhere the Project
  shows: the left side, tabs, titles, pages, menus, search and the right side. A Project without an icon
  has two letters: the first letters of its first two words ("Acme Billing" → AB), or the first two
  letters of one word ("Website" → WE). There is one component for the mark (`ProjectIcon`), so two
  places can never show it differently. **General** has its own mark, a circle.
- Topics of the same Project stay together, newest first. The Projects keep the user's order.
- **A group becomes one line.** ⌄ on its first row does this. The line shows the mark, the name, the
  number of topics, and the amber sign when one of them needs the user. › opens the group again.
- A click on a line opens the page of that Bot and that Project. It does not open the group.
- A group with one topic has no ⌄. The topic is already one line.
- Under a Project it is the same list from the other side. "Everyone" topics show only there.
- Each Bot and Project opens and closes with its own ⌄. **The app opens a list only when the user opens
  something in it, never closes one by itself, and remembers all of them.** At the first start, the lists
  of the Bots are open and those of the Projects are closed. A closed Bot shows what it does now, in
  plain words.
- The left side lists open topics only. A finished topic is on the page and in search.

**In the center there are two views.**

| View | Shows | Opens from |
| --- | --- | --- |
| **Topic** | One conversation. The title, and under it who and which Project | A topic row |
| **Page** | A list of topics, and a box that starts a new one | The name of a Bot or a Project, or a one-line group |

- **There is one page with three ranges:** all topics of a Bot (by Project), all topics of a Project (by
  person), or one Bot in one Project (what needs the user first). It looks and works the same.
- Each row on a page shows the title, the last sentence, and the state or the time.
- **The box on a page always starts a new topic. The box in a topic always continues it.** The user
  never has to think about which one it is: the text in the box says it.
- On the page of a Bot, the box has "General ⌄" (or the selected Project name). On the page of a Project,
  "To: Everyone ⌄". On the page of both, there is nothing to choose.
- The app names the topic from the first message. A click on the title changes it.
- In a topic, the Bot, the Project and "3 topics here" are links to the three pages, so the user can
  always go one step wider.
- The Bot remembers between topics. The user does not have to explain things again.

## 4. Crewmate: when you do not know whom to ask

- Crewmate is the chief of staff. It is first in the crew. It finds the right person, gives them the
  work, and brings back the answer.
- **Crewmate is a help, not a gate.** The user can always talk to each Bot directly.
- When nobody fits, Crewmate suggests a new person: "You have nobody for taxes. Add a Tax helper?" The
  user sees the job, the Projects and the access, and decides with one click.

## 5. The app does the setup

- **First open:** Crewmate says hello in one line, the box is ready, and three examples show the range:
  one from work, one from home, one for fun. A click puts the example in the box.
- **No tour, no wizard.** The first screen has the crew, the box and nothing else.
- **Adding a person** is a choice from ready people (work, home, fun), or one sentence: "Someone who
  helps me cook." Model, effort and files have good defaults, and stay under Details.
- **Ask late.** Ask for a folder, a sign-in or a permission when the work needs it, in the
  conversation that needs it.

First start without a provider: one card, "Connect an AI account, so your crew can work", with one
button. Settings no longer opens by itself, so the UX rules need no exception.

## 6. The words

| Word | Meaning for the user |
| --- | --- |
| **Bot** | A person on your crew |
| **Project** | A subject, with its files and topics |
| **Topic** | One conversation with a Bot about one thing |
| **Task** | Work that a Bot does while you do something else |

| Today | New |
| --- | --- |
| acting, running cli, waiting input, idle | Working: running tests · Needs you · Free |
| Session, New chat | Topic, New topic |
| Steer / Queue | Send now / Queue message |
| Chat without a Project | General |
| `#workspace`, group channel | Everyone |
| Attach a Bot to a Project | Add to the Project |
| Capabilities, `allowed_secrets`, SSH hosts | Permissions |
| `SOUL.md`, `AGENTS.md` | Character, Working rules |
| Schedules, triggers | Routines: "Every Monday at 9:00" |
| Worktree, Merge, Discard | Changes, Keep changes, Throw away |

**No "they" for a Bot.** The app calls a Bot by its name, or "it", or leaves the word out: "Queue message",
not "Tell them after this"; "Developer asks you when it needs more". Never "they", "them", "he" or "she".

Ids, branches, file names and tool names show only under **Details**. A button says what happens
("Keep changes"), not how it is done ("Merge worktree").

## 7. One window, three places

| Place | Question | Content |
| --- | --- | --- |
| **Left: who and what** | Whom do I need? | Search, Overview, **Crew** and **Projects** with their topics |
| **Center: talk** | What do we say? | One topic, or one page. The largest and calmest area |
| **Right: look closer** | What is behind this? | One task, file, change or Bot profile. Closed until opened |

- **Overview** opens first, and lists topics. It is the leader's view: who needs a decision, who works
  on what, and what was finished since the last visit. It shows signs, not content: a click goes to
  the conversation, and the user answers there. The box at the bottom writes to Crewmate, or to anyone
  with `@`.
- **The Bot profile** opens from the face. It reads like a page about a person: role, character,
  working rules, Projects, memory, permissions, routines. The user corrects a
  sentence directly, or tells the Bot: "Always write to me in short lists."
- Tasks live in the conversation where the user asked, as one card that updates in place.
- The left and right sides can be resized and closed (⌘B and ⌥⌘B). The app remembers this. In a narrow window the
  left side becomes a row of faces first, then the right side covers the center.

## 8. Search and filters

**One search for everything.** The box at the top left and ⌘K are the same search.

- **People come first,** then Projects, topics, messages, files and actions ("dark mode").
- Type a name and press Enter: you are with that person. This is the fastest way to go anywhere.
- Results show from the first letter. Before that, the list shows the last people and Projects.
- Each result has a face and a place: "Fix tax rounding · Developer · Acme Billing".
- Small typing errors are accepted. Enter opens the first result, the arrows move, Esc returns.
- **It never ends in "No results".** The last row is always **Ask Crewmate: "…"**.
- In a conversation, ⌘F searches that conversation only.

**A person or a Project is the filter.** Open Developer, and you see Developer's work. Open Acme
Billing, and you see its Bots and work. Groups that become one line keep the list short. So the left
side needs no filter buttons.

**The order is the user's.** Drag a Bot or a Project, or move it with ⌥↑ and ⌥↓. The first Bot keeps
⌘1. The app never sorts them again.

- Lists that can become long (files, finished work, a big crew) have one text field that filters while
  the user types, and at most three choices: "By Developer", "This week", "Failed".
- No filter panel and no Apply button. An active filter is always visible, with ✕ to clear it.
- A filter that hides something that waits for the user says so: "1 hidden item needs you".

## 9. Surfaces, cards and borders

**Fewer frames and blocks.** Space makes groups. Keep the number of blocks, boxes and frames in the
app low: every added frame or background block must be justified by clearly better UX/UI, never
added as a default.

**Show hover and state on the element itself.** Prefer changing an element's own view, state or
color (for example, changing text color on hover for an inline reference, or subtly shifting an
image's own appearance) rather than drawing a frame or gray background block around it. Add a fill
or frame only when it meaningfully improves clarity or click-target recognition.

| Element | Treatment |
| --- | --- |
| Page areas (left, center, right) | Different background. No line between them |
| Text of a Bot | Face and name, then text. No box |
| Message of the user | Quiet fill |
| Card | Quiet fill, no outline, no shadow |
| Message box and form fields | The only outlines, because the user types there |
| Menu, dialog | Shadow, because it is above the page |
| Table | Light lines between rows only |

**Cards are visible, and rare.** A card is one thing that the user can open or answer: a **decision**, a
**task** or a **result** (a file, a change, a plan). All other content is text.

- Never put a card in a card, or a frame around a group of cards.
- The whole card is one click target. It shows this on hover and on keyboard focus.
- A decision card is the only card with a state color and a filled button.

**Faces.** The face is the main way to recognize a Bot, so it is the only decoration in the app. It is
simple, drawn, and different in shape and not only in color. Face colors are muted, and never look
like a state. A Bot shows its face where it speaks, works or asks, and not two times in one row.

**One main action.** Each view has at most one filled button. Send is filled only when the box has
text. An action that the user needs often is always visible: hover is never the only way. Icons
without a word: only search, close, send, attach, settings and more (⋯).

**Text.** Three sizes: 16 for titles, 14 for reading, 12 for secondary information. Two weights. A
line has at most 75 characters. Space uses 4, 8, 16 and 24. Click areas are at least 28 px high, and
44 px on touch screens.

**Color.** Accent: actions only. Amber: needs you. Red: failed, or destroys something. Everything else
is neutral. Color always comes with a word or an icon.

## 10. Popups, pages and windows

A popup blocks the place where the user works, so it must be small and short.

| Need | Use | Size |
| --- | --- | --- |
| Choose one from a list | Menu at the control | Fits its content |
| Answer one question, or fill in at most three fields | Dialog | Fixed. No resize |
| Read, compare or watch something beside the conversation | Right side | **Resizable**, width remembered |
| Work for more than a minute (Files, Extensions) | Page in the center, with Back | Uses the window |
| Settings and secrets | The window that Core owns | Resizable, with a minimum size |

- **If a popup needs a resize handle, it must not be a popup.** Move it to the right side or to a page.
- A dialog never scrolls and never opens another dialog.
- Esc, ✕ and a click outside always close. Text that the user typed is kept.
- Back returns to the same place: same person, same scroll position, same draft.

## 11. Decisions

The user is the decision maker, so this is the most important moment in the app.

**A decision is a question from a person.** It has, in this order: who asks, what they want, why, and
what happens after. The first button is the narrowest permission.

> **Developer** needs you
> **May I read this folder?** `Documents/finance-export`
> "I want to compare the rounding with the finance export." *(the Bot's words, not checked)*
> **[Allow once]** Don't allow · More choices ⌄

- **A choice between ways comes with a recommendation:** "I suggest the train. It is 40 minutes
  longer and costs half." The user can take it with one click, choose another way, or type an answer.
- Facts that Core has checked and words from the Bot look different. A Bot can never draw a permission
  card itself.
- **Remember the answer only when asked.** "More choices" has "in this topic" and "always for
  Developer". The profile lists each permission, with **Take back**.
- A large or risky decision opens on the right side with all details before the button works.
- The user decides when to look. Nothing opens by itself.

## 12. As few steps as possible

A step is a click, a choice or a field. Typing the request is not counted.

| Job | Today | Limit |
| --- | --- | --- |
| Ask anyone for something, from the start screen | 3 (New chat, Project, Bot) | **0** |
| Ask one specific Bot | 2–3 | **1** (the face), or 0 with `@` |
| Go back to a topic | Scroll and look | **1** |
| Start a topic with a Bot about one Project | 3 | **2** (Bot and Project, from either door) |
| See what everybody does | Read all rows | **0** (Overview) |
| Allow a request | 2 (open, Allow) | **2** from anywhere, **1** in the conversation |
| See what a task did | Not possible | **1** |
| Keep the changes of a task | 2 (Merge, Confirm) | **1**, with Undo |
| Add a person to the crew | A form with files | **2** (choose, Add) |

- **Undo is better than "Are you sure?".** Ask first only when the action cannot be undone, or when
  data leaves the computer. Never show Undo for something that cannot be taken back: after "Allow
  once", the button says **Stop access**.
- **Never ask twice,** and never ask for what the app can find: paths, names, ids, versions.
- Each common action has a key, and the key shows beside the action.
- **Exception, security.** Fewer steps must never hide a consequence. Touch ID, and the review of code
  that gets more rights, stay as they are.

## 13. Always show what happens

A Bot is **Free**, **Working** or **Needs you**. A task is also **Done**, **Failed** or **Stopped**.

- *Working* says on what: "Working: running tests, 3 of 8". No false progress: without a real number,
  show the step and the time.
- *Done* shows the result first, then how it was made.
- *Failed* says what happened, what is safe, and what to do: "The tests failed. Your files did not
  change. **Try again** or **Show details**."
- The app reacts to each click in 0.1 seconds. The user can always type, and can always stop.

## 14. Depth for experts, one step away

| Level | Who | How to get there |
| --- | --- | --- |
| **1. Talk** | Everyone | Always visible: people, message, answer, stop |
| **2. Look** | Curious users | One click: steps, files, changes, the profile |
| **3. Control** | Experts | Details, Settings, `/` commands, keys, files on disk |

Nothing is removed for experts. If a new user must understand a level 3 word to go on, the screen is
wrong.

## 15. For everyone

- All jobs work with the keyboard only. Focus is always visible.
- Text contrast is at least 4.5:1, in light and dark mode.
- Movement explains a change and takes at most 0.2 seconds. Reduced motion turns it off. Nothing moves
  under the pointer.
- Long names wrap, or are cut at the end with the full name on hover. Layouts allow text that is 40%
  longer, for other languages.

A skin can change the look: the crew can be a list, an island or a bridge. But each skin puts the
Bots first, has both doors, and keeps the words, states, decisions and steps.

## How we test it

1. **Newcomer test.** Five people who have never used an agent get the app and no help. At least four
   of them do each job: ask for something, find who works on it, answer a question, return to a topic,
   add a person to the crew.
2. **"What is this?"** After one minute, ask them. "A team that works for me" is right. "A chat app"
   is wrong.
3. **Five seconds.** Show a screen for five seconds. They can say who, what about, and what to do.
4. **Steps.** More than the limit in section 12 is a bug.
5. **Remove one.** Remove a line, frame, icon or label. If nobody misses it, it stays out.

## What this is based on

| Principle | Used in |
| --- | --- |
| People expect what they know (Jakob) | Working with people, messages, ⌘K, Esc, Back |
| Match the real world (Nielsen) | Bot as a person, decision as a question, plain words |
| Recognition is easier than recall (Nielsen) | Faces, fixed places, recent people in search |
| Show the state, allow undo, prevent errors (Nielsen) | 12, 13 |
| Fewer choices make decisions faster (Hick) | One main action, a recommendation |
| Near and large targets are faster (Fitts) | Whole card is a target, menus at the control |
| Close things belong together (Gestalt) | Space in place of frames |
| Complexity moves, it does not go away (Tesler) | Crewmate and the app do the setup |
| Show detail when asked (progressive disclosure) | 14 |

## What the Core has, and what is missing

| Need | Today |
| --- | --- |
| A Bot has one personality and one memory in all topics | Ready (`SOUL.md`, `memory.append`) |
| A Bot works on several Projects | Ready (`project.settings.toml`, `bots`) |
| Crewmate sees the crew and gives work | Ready (`swarm.list_bots`, `bot.delegate_task`) |
| Several topics with one Bot, with or without a Project | Ready: these are today's sessions |
| A topic knows its Project | Ready: the session gets the context of its Project |
| "Everyone" in a Project | Ready with one group topic for each Project |
| Project icons | Ready (`project.settings.toml`, `icon`). Without one, two letters |
| Faces | Ready: the app draws one from the id of the Bot, and the user can choose another in the profile |
| The last sentence of a topic in a list | Ready (`chat_list`, `last_text`) |
| Changing the title of a topic | Ready (`chat_rename`). An empty title is automatic again |
| The user's own order of Bots and Projects | Ready (`crew_set_order`) |
| Search inside messages | Ready (`crew_search_messages`). It reads the newest messages, without an index |
| What a Bot remembers and may do, for the profile | Ready (`bot_memory_forget`, `bot_grants_list`, `bot_grant_take_back`) |
| A recommendation in a decision | Missing: a Bot can ask for permission, but it cannot send choices |

**Later, not now:**

- A Bot can read all Projects, also from a General topic. A Bot that is assigned to a Project can also
  write in it. This is a security change in the Core. Until then, access stays as it is.
- "Everyone" with several topics in one Project.

## Order of work

1. **Crew first.** Left side with topics under people and Projects, one-line groups, the page and the
   topic view, Overview, new words. Interface only.
   **Built** in the Classic Dashboard, 2026-12-23 (task `T6.13` in the
   [plan](plan/06-macos-host-and-skin-sdk.md)). Task `T6.14` added the last sentence of a topic,
   changing a title, the user's own order, and sides that the user can resize and close. Not yet:
   "what was finished since the last visit" on the Overview, and the row of faces in a narrow window.
2. **Persons, not settings.** **Built** (`T6.14`): choosing a face, the Bot profile. Not yet: adding a
   person in two steps, names on all work.
3. **Decisions.** **Built** (`T6.14`): the decision card, and the review of a large decision on the
   right side. Not yet: recommendations and choices, **Stop access** after "Allow once".
4. **Look closer and find.** **Built** (`T6.14`): search inside messages. Not yet: files and actions in
   the search, small typing errors, ⌘F in a conversation, task history on the right side, popups
   become pages.
5. **Newcomer test,** then correct what failed. Do a small one after step 1 also.
