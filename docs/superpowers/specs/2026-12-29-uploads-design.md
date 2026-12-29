# Uploads With Pictures

**Status:** approved 2026-12-29.

**Why:** recognize an old upload at a glance and get its link again, whatever service took it.

**Goals**

- Every upload Chroma makes is remembered on this PC: small picture, link, name, time, service, clip or screenshot. This includes clips, edited screenshots, the screen-selection tool, and uploads from the regular app.
- Chroma Native gets an Uploads page on Windows and Linux: a picture grid, newest first, that stays when the uploader changes. Clips show their first frame. Each upload can be copied as a link, opened in the browser, or removed from the list.
- Removing it doesn't delete the file online, and the question before it says so.
- The twink.forsale history in Settings > Sharing shows the picture of uploads Chroma made. Other files keep the icon. Move to Trash still works.

**Non-goals:** pictures of files uploaded by other apps, uploads made before this change, a page in the regular app, deleting files at a ShareX service.

**Approaches**

1. Remember uploads on this PC (chosen). Works the same for every service, needs no downloads.
2. Ask each service. ShareX uploaders have no way to list files, so it could only ever work for twink.forsale.
3. Download pictures from the links. A link may lead to a web page, and every look at the page would contact the service.

**Calls made while writing this**

- One pair of files per upload (`<id>.json`, `<id>.jpg`) in `uploads` beside the settings, so the apps and the screenshot tool can write at the same time without a lock.
- A failure to remember an upload never fails the upload.
- An upload moved to Trash from the history also leaves the Uploads page, because its link no longer works.
- An upload that finishes after the user left is remembered, because the file is online.
- 60 uploads are shown at first, with a button for more.
