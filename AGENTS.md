# UI work

Before changing a screen, skin or shared UI component, read and follow
[the UX rules](docs/ux-rules.md) and [the design principles](docs/design-principles.md).

For the default desktop appearance, use the
[Classic Dashboard stylesheet](packages/bundled/skin-classic-dashboard/style.css)
as the reference. Follow the [Skin SDK style rules](packages/skin-sdk/README.md#rules-for-styles)
when changing shared components.

# When a task is done

Rebuild and install the app: run `./run.sh` from the main checkout, after the change is
on `main`. Do not wait to be asked. If the app is running, it keeps running and its tray
menu offers "Restart to Update". If the build fails, fix the cause and run it again, or
report the error.
