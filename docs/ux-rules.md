# UX Rules

Rules for every screen of Bot Swarm: the desktop app, the skins, the trusted Core pages and the
mobile client. A change that breaks a rule needs a decision by the owner first.

## 1. One context, no interruptions

The user works in many contexts at the same time: the chat with one Bot, the group chat of a
Project, the Packages view, a Settings page, a folder in another app. At each moment the user
is in one of them.

**Rule.** All work stays in its context. When something happens in a context where the user is
not, it waits there until the user goes to that context. It does not come to the user.

### What must not happen

- A window, dialog or popup that opens because of work in another context.
- A window that comes to the front, or takes the keyboard focus, when the user did not ask.
- A view that changes to another chat, Project or page by itself.
- Content of another context shown in the current one "for convenience".

This also applies to important things: an approval, an access request, a failed task, a
finished update. Important is not the same as urgent, and the user decides when to look.

### What is fine

Signs that show state and do not need an answer now:

- a count or a dot on the control that opens the context (a Bot row, a Project, the Packages
  button);
- status in the sidebar and in the tray menu;
- a system notification;
- a line in the chat that the event belongs to.

A sign must not take the focus, cover content, or block input.

### Where a thing belongs

Each item has one owner, and the owner gives the context:

| The item is about | It waits in |
| --- | --- |
| a Bot | the chats of that Bot |
| a task | the chat that started it |
| a Project, and no Bot | every chat of that Project |
| neither | the Packages view |

When the Bot or the Project of an item no longer exists, the item moves to the next context
that does (the Project, then the Packages view). An item never waits where the user cannot go.

### When the user asks

An action of the user is not an interruption. A click on a tray item, a button or a shortcut
may open a window and take the focus. The result must stay in the context of that action.

### How to apply it

Before code opens, shows or focuses something, ask: *did the user ask for this, here, now?*

- Yes: do it in the context where the user asked.
- No: record it, show a sign on the context it belongs to, and wait.

### Example: approvals

Approvals follow this rule (`packages/skin-sdk/src/components/approvals/ApprovalPanel.tsx`,
`apps/bs-desktop/src/approval_inbox.rs`). Core never opens a window for an approval. The item
waits in the approval panel of its context: above the message box of the chat, or at the top
of the Packages view. In other places the user sees only counts: on the Bot row, on the Project
row, on the Overview, on the Packages button and in the tray menu. When the chat is not open, nothing
shows. The approval is there when the user opens the chat.

A small decision has its answers on the card. A large one (a package change, a settings change, a
pull request, a self-update) has only **Review** there. Review opens it on the right side with all
details, and the answers are below them. The right side opens because the user clicked, and never by
itself.

### Example: several topics of a Bot

A Bot has several topics; the left side lists them under the Bot and under their Project
(`packages/skin-sdk/src/components/crew/CrewSidebar.tsx`). A task reports back in the topic that
started it, also when the user has opened another topic since. That topic moves up in its group; the
open topic stays open, and the center does not switch to the other one.

When the user finishes a topic, it leaves the left side and goes to "Finished" on the page of its Bot
and Project. If that topic is open, it stays open: the center shows its history and a Resume button.
Nothing opens another topic in its place.

A list opens only when the user opens something in it, and never closes by itself.

### Known exception

On the first start, when no provider is set up, the app opens Settings on **Providers &
Sign-in**. The user started the app and no other context can work yet, so nothing is
interrupted.

## 2. The crew and the screens

[Design Principles](design-principles.md) is the specification: Bots are persons on the user's crew,
a Bot and a Project are two equal doors to the same topics, and a Project shows its icon (or two
letters) everywhere. It also says how surfaces, cards, borders, popups, search and states work.

## 3. Implement and review

The [Classic Dashboard stylesheet](../packages/bundled/skin-classic-dashboard/style.css)
defines the default appearance in light and dark mode. Other skins can have their own
palettes. Keep the meaning of each state consistent.

Use the [Skin SDK style rules](../packages/skin-sdk/README.md#rules-for-styles) for shared
components. Set Classic Dashboard tokens on `:root` in its own stylesheet so derived
colors and dialogs use the same palette. Keep skin-specific choices out of shared SDK
defaults.

For a visual change, check the affected screens with representative data.

- [ ] Can someone identify the current context, the next action and anything waiting
  for a decision at a glance?
- [ ] In light and dark mode, can they distinguish selected, focused, disabled,
  waiting and failed states? Can they complete the task with the keyboard?
- [ ] At normal and narrow widths, do long names, dense lists and empty states leave
  the main action accessible? Check that controls do not overlap or shift on hover.
- [ ] Are blocks, frames and hover backgrounds kept to a minimum — each justified by
  better UX rather than added by default — preferring changes to the element's own
  color, view or state?
- [ ] Does background activity leave the user's selection, focus and draft intact?

Further reading includes [Refactoring UI](https://refactoringui.com/) on spacing and
visual hierarchy and [IBM Carbon's dashboard guide](https://v10.carbondesignsystem.com/data-visualization/dashboards/)
on prioritizing information.
