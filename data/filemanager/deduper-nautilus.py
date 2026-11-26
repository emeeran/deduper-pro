"""Files (Nautilus) extension: "Find Duplicates" on folders opens Deduper with them."""
import subprocess
from gi.repository import GObject, Nautilus


class DeduperMenu(GObject.GObject, Nautilus.MenuProvider):
    def _open(self, _item, files):
        paths = [f.get_location().get_path() for f in files if f.get_location().get_path()]
        if paths:
            subprocess.Popen(["deduper-gtk", *paths], start_new_session=True)

    def _item(self, files, name):
        if not files or not all(f.is_directory() for f in files):
            return []
        item = Nautilus.MenuItem(name=name, label="Find Duplicates", tip="Look for duplicate files with Deduper", icon="dev.deduper.Deduper")
        item.connect("activate", self._open, files)
        return [item]

    def get_file_items(self, *args):
        files = args[-1]
        return self._item(files, "Deduper::FindDuplicates")

    def get_background_items(self, *args):
        folder = args[-1]
        return self._item([folder], "Deduper::FindDuplicatesHere")
