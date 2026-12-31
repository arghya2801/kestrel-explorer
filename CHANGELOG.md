# Changelog

Notable changes to Kestrel. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/).

Add a line under **Unreleased** with each change. When cutting a release, rename that section to the version and paste it into the GitHub release body.

## [Unreleased]

### Fixed
- Settings refused to save with "Column width must be between 20 and 10000" while This PC was open or a column was hidden, and closing Kestrel on This PC could bring the file list back with no columns.

## [1.5.1] - 2026-12-25

### Changed
- New tab opens at the end of the tab strip, on This PC. If you already use Kestrel, your saved choice of folder stays; change it in Settings > Tabs > New tabs open. Duplicate tab still opens beside its tab, on the same folders. (#48)

### Fixed
- A split tab's second pane lost its Back and Forward history when the tab was duplicated or reopened, and after a restart. (#48, #41)
- Portable mode copied old File Explorer Pro settings on its first run. (#43)
- Key bindings saved while keys.txt was being read could be ignored until the next save.

## [1.5.0] - 2026-12-04

### Added
- SFTP servers, through Windows' own OpenSSH client. Save servers in More > SFTP servers (or the command palette): host, port, user, key file and start folder; passwords go to Windows Credential Manager. Saved servers appear in the sidebar. Browse them like folders, open files (a downloaded copy opens), upload and download by paste, drag into a server folder or copy/move to the other pane, and rename, delete or make folders on the server. Transfers never overwrite an existing item. Unknown host keys ask before connecting. (#30)
- View > Columns: every parent folder of the open one as a column left of the file list, each listing its subfolders with the path's folder tinted; click any to open it. The columns scroll sideways (scroll bar, Shift+wheel or a touchpad swipe) and start next to the file list. (#31)
- Right-click "Open in terminal" opens the selected folder, or the open one. (#29)
- Right-click "Open in Notepad++", or in any editor set in Settings > Keyboard > Editor.
- Each tab keeps its Back and Forward history across restarts.

### Changed
- Rows show before the drive's free space is known; the free space follows.
- Folder sizes show "+" when part of a folder couldn't be read, and "?" when none of it could.
- Undo and Redo after an operation that stopped partway reverse only the items that finished; a cancelled operation reads Cancelled in File operations.
- Only the first Kestrel running owns the saved session; another one started beside it opens its own windows without overwriting the session.
- Compare panes updates the toolbar once instead of once per selected row.

### Fixed
- Preferences reset after a restart when Settings wasn't opened that session. (#28)
- Names with unusual characters (unpaired UTF-16 surrogates) could reach the wrong file in file operations, search and folder sizes.
- The full Windows menu and Properties failed for search results from different folders.
- An older sort could replace a newer one after grouping or folder sizes changed.
- `modified:` filters with some inputs (`<7é`, very large ages) could fail.
- Search entered protected system folders when hidden items were shown.
- Hiding the preview pane could still start or show a pending preview.
- File lists pasted or dropped from older non-Unicode programs decoded names wrongly.
- A replaced listing of a slow or large folder kept running; it now stops early.
- Content search read whole large files and ignored Esc until a folder finished.
- Saves from two Kestrel processes at once could interfere.

## [1.4.0] - 2026-11-05

### Added
- Tabs: a close button on the active and hovered tab; drag tabs to reorder them; Ctrl+Shift+T reopens the last 10 closed tabs; Ctrl+1 to Ctrl+8 pick a tab and Ctrl+9 the last; the tab menu has Move left/right, Reopen closed tab, Close other tabs and Close tabs to the right.
- Middle-click a folder to open it in a tab behind the current one.
- A full tab strip scrolls with the mouse wheel, and keeps + and a new all-tabs menu at its right.
- Deep or squeezed addresses show "…" for the folders left out; click it to go to one.
- A command palette (Ctrl+Shift+P, or Help > Find a command or shortcut) finds any command by name or by its keys and runs it.
- Toolbar buttons have tooltips naming their command and shortcut; every menu item shows its shortcut.
- A Sort button with the sort key, its direction and Group by. View now has the layout, then Show, Panes and Tabs submenus.
- This PC shows drives as tiles under "Devices and drives" and "Network locations", with a bar for the space used and "X free of Y".
- Vertical tabs have their own full-height column at the right, with a "Tabs" heading and its own +, a clear active row, close buttons and drag to reorder. Drag its edge to resize it. It collapses to lettered badges, and resting the mouse on the collapsed column widens it over the file list to show the names. Each window remembers the width and whether it's collapsed.
- Settings has seven pages and many new options: accent color, text size, row spacing, toolbar labels, status bar, title path; file name extensions, protected system files, folders first, single-click opening, double-click to go up, asking before recycling, size units, date style; where new tabs open, close buttons, closing the last tab; sidebar sections and following the open folder; the terminal; and a Keyboard page that rebinds any command without a restart.

### Changed
- Tab names dim the parent folder. A split tab is named by its left pane, and its tooltip shows both paths.
- Duplicate tab copies both panes and the split.
- Splitting narrows the Name column so Type and Size stay visible; unsplitting restores it.
- The active pane's path label no longer starts with "Active:", except in high contrast.

### Fixed
- Arrow keys in the vertical tab list no longer switch tabs as they move, or open a new tab from the last row; Enter or a click chooses.
- Shortcuts such as Ctrl+W work while a tab control has the focus, and Tab reaches the tab strip or list.
- Ctrl+Shift+T opened a blank tab.
- Clicking between split panes renamed the tab.
- New tabs showed "Loading…" before their folder name.
- Dark mode Settings: readable checkbox labels, dark page tabs, combo boxes and buttons, and no grey bands behind labels.
- Switching tabs no longer flickers. New lists are styled once, a switch repaints the window once, the old tab's list no longer leaves a blank frame, and the toolbar and address fields are drawn off-screen before they reach the screen.

## [1.3.2] - 2026-11-04

### Fixed
- Closing a window releases its toolbar icon font, preventing GDI resource growth when repeatedly opening windows.
- The stress runner clears keyboard modifiers when refreshing, so a held Shift key cannot trigger a pane copy. Shutdown now reports background operations that fail to finish within ten seconds.
- Periodic session saves run on a background worker. Settings and session writes no longer hold the window state lock during disk I/O. (#23)
- Tabs always include their parent folder, even when there is no other matching tab. (#24)
- This PC and the sidebar include connected phones and other shell devices without drive letters. Opening a device uses Windows' device browser. (#25)
- MSI setup now has destination, progress and completion screens. The installer previously had no setup dialogs. The office machine's reported failure still needs retesting. (#22)

## [1.3.1] - 2026-10-22

### Added
- An MSI installer in each release. It needs no administrator rights, installs to %LOCALAPPDATA%\Programs\Kestrel with a Start menu shortcut, replaces older versions, and keeps your settings when uninstalled.
- This PC: click it in the sidebar, or type it in the address bar, for a page listing the drives with their type, free space and size. Up from a drive's root goes there, and a drive that disappears while open falls back to it. (#19)
- Tabs above the sidebar: View > Tabs above the sidebar, or a tab's right-click menu, lists the tabs in a column above the sidebar instead of along the top. Each window remembers the choice. (#16)
- Split panes: Open in other pane for folders in the list and the sidebar (it splits the view if needed); Copy to other pane (Shift+F5) and Move to other pane (Shift+F6); View > Swap panes (Ctrl+U); View > Show this folder in the other pane (Ctrl+Shift+U). (#17)
- Pin to Quick access and Unpin from Quick access on the right-click menus of the file list and the sidebar. The sidebar's menu also opens a folder in a new tab, in the other pane, or its Properties. (#15)
- Hovering a tab or a sidebar item shows its full path. (#18)
- A 7-Zip submenu on the file list's right-click menu when 7-Zip is installed: Open archive, Extract files…, Extract Here, Extract to "name\", Test archive, Add to archive…, Add to "name.7z" and Add to "name.zip". It runs 7-Zip's own programs, which show their progress and errors; Undo doesn't cover them.

### Changed
- Tabs on different folders of the same name add the parent folders that tell them apart ("MFA221 · bin", "MFA221 · target"). Quick access names pinned folders the same way instead of by their full path. (#18)
- Desktop, Downloads and the other standard folders can be unpinned from Quick access. (#15)
- The active split pane's path label is tinted with the Windows accent color, and the other pane's is dimmed. (#17)

## [1.3.0] - 2026-10-21

### Added
- View > Group by date shows a folder in Explorer's date groups (Today, Yesterday, Earlier this week, Last week…), keeping your sort inside each group. Each folder remembers it, so Downloads can stay grouped while other folders don't.
- A + button after the last tab opens a new tab.
- Duplicate tab, from a tab's right-click menu or Ctrl+Shift+K.
- View > Show in sidebar (Ctrl+Shift+E) expands the sidebar to the open folder.

### Changed
- Each folder remembers its own sort. Folders you haven't sorted use the default sort from Settings > File list, instead of whatever sort you last picked elsewhere.
- The sidebar no longer expands to every folder you open; use Show in sidebar when you want it.
- Column lines in Details view are a faint 1px line instead of the list theme's heavy 2px one.

### Fixed
- Shift+mouse wheel scrolls the file list sideways.
- Sorting by size uses the folder sizes from View > Calculate folder sizes, and re-sorts when they finish.

## [1.2.1] - 2026-10-15

### Added
- Middle-click a tab to close it.

### Changed
- A redesigned top bar: flat buttons with icons, a rounded address bar whose breadcrumbs fit their names, a search-style filter box, toolbar groups with separators, and tabs that open into the folder below. Focused text boxes show a line in your Windows accent color. Light and dark themes both get the new look; high contrast keeps Windows' own drawing.

## [1.2.0] - 2026-10-15

1.1.0 was never released, so this release also carries its changes.

### Added
- Two independent folder panes in one window. Ctrl+Shift+S toggles the split and F6 focuses the other pane. Each tab remembers its panes.
- View > Sync pane navigation repeats entering a subfolder or going up in the other pane. View > Compare panes selects the files each pane lacks or has with another size or date.
- A command toolbar below the address bar, with narrow-window overflow under More.
- Settings pages for appearance, file list, startup and window, and an F1 keyboard shortcut guide.
- Breadcrumb navigation, Quick access pins, recent folders, Open terminal here and a File operations status window.
- Ctrl+Z and Ctrl+Y undo and redo copies, moves, renames, new folders and deletes, including restoring from the Recycle Bin.
- Batch rename: F2 on several items opens find/replace with `#` numbering, a live preview and a single undo.
- A thumbnail grid in four sizes. Ctrl+mouse wheel changes the size, and thumbnails scale with the display.
- Date created and Attributes columns, shown or hidden from a right-click on the column headers.
- View > Calculate folder sizes fills the Size column for folders. Esc stops it.
- The filter understands `size:>10MB`, `size:<1KB`, `modified:<7d` and `modified:>2w`. Subfolder search also accepts `content:word`.
- .zip files open as folders through Windows' built-in zip support.
- The status bar shows the selection count and size, and the drive's free space.
- Alt+Enter opens Properties.
- Your own key bindings in `keys.txt`, listed first in the F1 guide.
- Portable mode: an empty file named `portable` beside kestrel.exe keeps all data in a KestrelData folder there.
- An optional "Open in Kestrel" entry on folder and drive menus, set on the Settings Startup page.
- Help > Check for updates opens the releases page. Kestrel sends nothing on its own.
- Screen readers get names for the address bar, filter, file lists, sidebar and tab strip. Windows high-contrast mode uses the contrast colors.

### Changed
- Tabs, panes and windows are saved every 30 seconds and at sign-out or restart, so they come back after a crash.
- First paint is faster: the median release launch went from 99 ms to 79 ms on the same machine.
- Thumbnails load on bounded workers with a cache, and off-screen icon requests are cancelled.
- The sidebar follows the current folder and pages branches with thousands of children.

### Fixed
- Properties in Windows' full context menu failed silently because the helper process never initialized OLE.
- Starting Kestrel with a quoted drive root such as `"C:\"` now opens that drive.
- Folders restored at startup are queued instead of dropped when all listing workers are busy.
- Dark-mode column headings and pane labels are readable.
- Pressing Back or Forward twice while a folder is still loading moves two steps, not one.
- Network computers with no shares list as empty instead of failing.

## [1.0.0] - 2026-10-10

First release: tabs, side-by-side windows, previews, filtering and search, dark mode, network browsing, drag and drop, and Windows' full context menu in a helper process.
