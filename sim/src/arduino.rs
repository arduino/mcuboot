// Copyright (c) Arduino s.r.l. and/or its affiliated companies
//
// SPDX-License-Identifier: Apache-2.0

// Tests of the Arduino MCUboot hooks (core loader/mcuboot_hooks), included in
// image.rs so that they use its helpers. Built with the arduino-hooks feature.

impl Images {
    /// A permanent request as MCUboot's USB DFU and Zephyr's
    /// boot_request_upgrade() leave it (boot_set_next()): magic, image_ok
    /// and swap info PERM in the secondary trailer. The images come with
    /// the magic already written.
    #[cfg(feature = "arduino-hooks")]
    fn mark_arduino_permanent(&self, flash: &mut SimMultiFlash) {
        self.mark_permanent_upgrades(flash, 1);
        for image in &self.images {
            let slot = &image.slots[1];
            let dev = flash.get_mut(&slot.dev_id).unwrap();
            let mut info = vec![dev.erased_val(); dev.align()];
            info[0] = 3; // BOOT_SWAP_TYPE_PERM, image 0
            dev.write(slot.trailer_off + c::boot_max_align(), &info).unwrap();
        }
    }

    /// try_upgrade() with an Arduino permanent request.
    #[cfg(feature = "arduino-hooks")]
    fn try_arduino_perm_upgrade(&self, stop: Option<i32>) -> (SimMultiFlash, i32) {
        let mut flash = self.flash.clone();
        self.mark_arduino_permanent(&mut flash);

        let mut counter = stop.unwrap_or(0);
        let (first_interrupted, count) = match c::boot_go(&mut flash, &self.areadesc,
                                                          Some(&mut counter), None, false) {
            x if x.interrupted() => (true, stop.unwrap()),
            x if x.success() => (false, -counter),
            x => panic!("Unknown return: {:?}", x),
        };

        counter = 0;
        if first_interrupted {
            match c::boot_go(&mut flash, &self.areadesc, Some(&mut counter), None, false) {
                x if x.interrupted() => panic!("Shouldn't stop again"),
                x if x.success() => (),
                x => panic!("Unknown return: {:?}", x),
            }
        }

        (flash, count - counter)
    }

    /// Writes an upload to slot 1 as the loader's USB DFU leaves it: the
    /// image (0: old, 1: new), changed by `edit` (an upload that went
    /// wrong), at the image offset, in erased sectors, with the trailer
    /// erased; other sectors keep what they held. With `first_sector`, the
    /// sector before the image (swap-using-offset) is erased too, as
    /// flash_img and MCUboot's DFU do.
    #[cfg(feature = "arduino-hooks")]
    fn stage_arduino_upload(&self, flash: &mut SimMultiFlash, which: usize, first_sector: bool,
                            edit: &dyn Fn(&mut Vec<u8>)) {
        for image in &self.images {
            let slot = &image.slots[1];
            let dev = flash.get_mut(&slot.dev_id).unwrap();
            let mut buf = match which { 0 => &image.primaries, _ => &image.upgrades }.find(1).clone();
            edit(&mut buf);
            let align = dev.align();
            buf.resize(buf.len().div_ceil(align) * align, dev.erased_val());
            let mut off = slot.base_off;
            if Caps::SwapUsingOffset.present() {
                off += boot_sector_size(dev);
            }
            let sectors: Vec<(usize, usize)> = dev.sector_iter()
                .map(|s| (s.base, s.size))
                .filter(|&(base, size)| base >= slot.base_off && base < slot.base_off + slot.len &&
                        ((base < off + buf.len() && base + size > off) ||
                         base + size > slot.trailer_off ||
                         (first_sector && base == slot.base_off)))
                .collect();
            for (base, size) in sectors {
                dev.erase(base, size).unwrap();
            }
            dev.write(off, &buf).unwrap();
        }
    }

    /// Erases slot 1 (an empty slot before an upload).
    #[cfg(feature = "arduino-hooks")]
    fn erase_arduino_slot1(&self, flash: &mut SimMultiFlash) {
        for image in &self.images {
            let slot = &image.slots[1];
            flash.get_mut(&slot.dev_id).unwrap().erase(slot.base_off, slot.len).unwrap();
        }
    }

    /// A permanent request, as the loader's boot_request_upgrade() and
    /// MCUboot's DFU write it.
    #[cfg(feature = "arduino-hooks")]
    fn request_arduino_permanent(&self, flash: &mut SimMultiFlash) {
        self.mark_upgrades(flash, 1);
        self.mark_arduino_permanent(flash);
    }

    /// Boots until one writes nothing (at most 3): true when each boot
    /// succeeds and leaves a whole image in slot 0, and the last one the
    /// `slot0` image (0: old, 1: new, None: either).
    #[cfg(feature = "arduino-hooks")]
    fn arduino_boots_settle(&self, flash: &mut SimMultiFlash, slot0: Option<usize>) -> bool {
        for _ in 0 .. 3 {
            let mut counter = 0;
            if !c::boot_go(flash, &self.areadesc, Some(&mut counter), None, false).success() ||
                !(self.verify_images(flash, 0, 0) || self.verify_images(flash, 0, 1)) {
                return false;
            }
            if counter == 0 {
                return slot0.map_or(true, |against| self.verify_images(flash, 0, against));
            }
        }
        false
    }

    /// Arduino hooks, uploads that went wrong: the old image keeps booting.
    #[cfg(feature = "arduino-hooks")]
    pub fn run_arduino_bad_uploads(&self) -> bool {
        if !Caps::Bootstrap.present() || !self.is_swap_upgrade() {
            return false;
        }

        let mut fails = 0;
        let corrupt = |buf: &mut Vec<u8>| { let mid = buf.len() / 2; buf[mid] ^= 0xff; };
        let truncate = |buf: &mut Vec<u8>| { let half = buf.len() / 2; buf.truncate(half); };

        // 1. A corrupted upload with a permanent request (USB DFU): not
        // installed, and the request does not make the old image invalid.
        // 2. The same with an upload cut halfway, into an empty slot (a
        // stale tail of the same image would complete it).
        for (name, edit) in [("1. Corrupted", &corrupt as &dyn Fn(&mut Vec<u8>)),
                             ("2. Truncated", &truncate)] {
            let mut flash = self.flash.clone();
            self.erase_arduino_slot1(&mut flash);
            self.stage_arduino_upload(&mut flash, 1, true, edit);
            self.request_arduino_permanent(&mut flash);
            if !self.arduino_boots_settle(&mut flash, Some(0)) {
                warn!("{} upload with a request: old image lost", name);
                fails += 1;
            }
        }

        // 3. An upload cut halfway without a request: nothing happens.
        let mut flash = self.flash.clone();
        self.stage_arduino_upload(&mut flash, 1, false, &truncate);
        let mut counter = 0;
        if !c::boot_go(&mut flash, &self.areadesc, Some(&mut counter), None, false).success() ||
            counter != 0 || !self.verify_images(&flash, 0, 0) {
            warn!("3. Truncated upload without a request: {} writes", -counter);
            fails += 1;
        }

        // 4. A request torn by a reset (boot_set_next() writes magic,
        // image_ok, swap info): the board boots a whole image and settles.
        // MCUboot takes the magic alone as a test request, and magic and
        // image_ok as a permanent swap, without the hooks.
        for torn in 1 ..= 2 {
            let mut flash = self.flash.clone();
            self.stage_arduino_upload(&mut flash, 1, true, &|_| ());
            self.mark_upgrades(&mut flash, 1);
            if torn == 2 {
                self.mark_permanent_upgrades(&mut flash, 1);
            }
            if !self.arduino_boots_settle(&mut flash, None) {
                warn!("4. Request torn after {} of 3 writes: no whole image", torn);
                fails += 1;
            }
        }

        if fails > 0 {
            error!("{} bad upload failures", fails);
        }

        fails > 0
    }

    /// Arduino hooks, uploads on top of earlier updates and the boot modes
    /// around them.
    #[cfg(feature = "arduino-hooks")]
    pub fn run_arduino_upload_scenarios(&self) -> bool {
        if !Caps::Bootstrap.present() || !self.is_swap_upgrade() {
            return false;
        }

        let mut fails = 0;
        let boot = |flash: &mut SimMultiFlash| {
            c::boot_go(flash, &self.areadesc, None, None, false).success()
        };
        // The OTA test update of the images, swapped in and not confirmed:
        // slot 0 holds the new image in its trial, slot 1 the old one.
        let mut trial = self.flash.clone();
        if !boot(&mut trial) || !self.verify_images(&trial, 0, 1) {
            warn!("Test swap failed");
            return true;
        }

        // 1. A USB upload (of the old image) during the trial window, and
        // 2. after the test update was confirmed: installed for good.
        let mut confirmed = trial.clone();
        self.mark_permanent_upgrades(&mut confirmed, 0);
        for (name, start) in [("1. During the trial", &trial), ("2. After the confirm", &confirmed)] {
            let mut flash = start.clone();
            self.stage_arduino_upload(&mut flash, 0, true, &|_| ());
            self.request_arduino_permanent(&mut flash);
            if !self.arduino_boots_settle(&mut flash, Some(0)) ||
                !self.verify_trailers(&flash, 0, BOOT_MAGIC_GOOD, BOOT_FLAG_SET, BOOT_FLAG_SET) {
                warn!("{}: upload not installed for good", name);
                fails += 1;
            }
        }

        // 3. A request with nothing uploaded and 4. with an image too large
        // for the slot: the old image boots, without a detour into DFU.
        let too_large = |buf: &mut Vec<u8>| {
            let len = (buf.len() as u32) << 4;
            buf[12 .. 16].copy_from_slice(&len.to_le_bytes()); // ih_img_size
        };
        for (name, edit) in [("3. Nothing uploaded", None),
                             ("4. Image too large", Some(&too_large as &dyn Fn(&mut Vec<u8>)))] {
            let mut flash = self.flash.clone();
            self.erase_arduino_slot1(&mut flash);
            if let Some(edit) = edit {
                self.stage_arduino_upload(&mut flash, 1, true, edit);
            }
            self.request_arduino_permanent(&mut flash);
            let mut io = c::ArduinoBootIo::default();
            if !c::arduino_boot(&mut flash, &self.areadesc, &mut io) || io.boot_rc != 0 ||
                io.dfu_entered != 0 || !self.arduino_boots_settle(&mut flash, Some(0)) {
                warn!("{}: {:?}", name, io);
                fails += 1;
            }
        }

        // 5. The loader's own DFU boot mode (LOADER_DFU_BOOT_MODE) is for the
        // image: MCUboot leaves it and boots.
        let mut flash = self.flash.clone();
        let mut io = c::ArduinoBootIo { boot_mode: 120, ..Default::default() };
        if !c::arduino_boot(&mut flash, &self.areadesc, &mut io) ||
            io.dfu_entered != 0 || io.boot_mode != 120 || io.boot_rc != 0 {
            warn!("5. Loader DFU boot mode: {:?}", io);
            fails += 1;
        }

        // 6. No bootable image and a bad download in MCUboot's DFU: back into
        // DFU, not a boot of the bad image.
        let mut flash = self.flash.clone();
        for image in &self.images {
            for slot in &image.slots {
                flash.get_mut(&slot.dev_id).unwrap().erase(slot.base_off, slot.len).unwrap();
            }
        }
        self.stage_arduino_upload(&mut flash, 1, true, &|buf| { let mid = buf.len() / 2; buf[mid] ^= 0xff; });
        self.request_arduino_permanent(&mut flash);
        let mut io = c::ArduinoBootIo { boot_mode: 1, ..Default::default() };
        if c::arduino_boot(&mut flash, &self.areadesc, &mut io) ||
            io.dfu_entered != 1 || io.rebooted != 1 || io.boot_mode != 1 {
            warn!("6. No image, bad download: {:?}", io);
            fails += 1;
        }

        // 7. A DFU request during the trial window, without a download: DFU,
        // then the revert.
        let mut flash = trial.clone();
        let mut io = c::ArduinoBootIo { boot_mode: 1, ..Default::default() };
        if !c::arduino_boot(&mut flash, &self.areadesc, &mut io) || io.boot_rc != 0 ||
            io.dfu_entered != 1 || io.boot_mode != 0 || !self.arduino_boots_settle(&mut flash, Some(0)) {
            warn!("7. Trial window, no download: {:?}", io);
            fails += 1;
        }

        // 8. A bad download in that DFU, 9. a bad loader upload and 10. an
        // aborted one during the trial window: they overwrite the old image the
        // revert needs, so the image in its trial is confirmed and boots.
        let corrupt = |buf: &mut Vec<u8>| { let mid = buf.len() / 2; buf[mid] ^= 0xff; };
        let truncate = |buf: &mut Vec<u8>| { let half = buf.len() / 2; buf.truncate(half); };
        // (The aborted upload is of the new image: half of the old one would
        // leave it whole.)
        for (name, boot_mode, which, edit, request) in
                [("8. Trial window, bad DFU download", 1, 0, &corrupt as &dyn Fn(&mut Vec<u8>), true),
                 ("9. Trial window, bad upload", 0, 0, &corrupt, true),
                 ("10. Trial window, aborted upload", 0, 1, &truncate, false)] {
            let mut flash = trial.clone();
            self.stage_arduino_upload(&mut flash, which, true, edit);
            if request {
                self.request_arduino_permanent(&mut flash);
            }
            let mut io = c::ArduinoBootIo { boot_mode, ..Default::default() };
            if !c::arduino_boot(&mut flash, &self.areadesc, &mut io) || io.boot_rc != 0 ||
                io.boot_mode != 0 || !self.arduino_boots_settle(&mut flash, Some(1)) ||
                !self.verify_trailers(&flash, 0, BOOT_MAGIC_GOOD, BOOT_FLAG_SET, BOOT_FLAG_SET) {
                warn!("{}: {:?}", name, io);
                fails += 1;
            }
        }

        // 11. An OTA test request during the trial window: the new image is
        // swapped in for its own trial, not confirmed.
        let mut flash = trial.clone();
        self.stage_arduino_upload(&mut flash, 0, true, &|_| ());
        self.mark_upgrades(&mut flash, 1);
        let mut io = c::ArduinoBootIo::default();
        if !c::arduino_boot(&mut flash, &self.areadesc, &mut io) || io.boot_rc != 0 ||
            !self.verify_images(&flash, 0, 0) ||
            !self.verify_trailers(&flash, 0, BOOT_MAGIC_GOOD, BOOT_FLAG_UNSET, BOOT_FLAG_SET) {
            warn!("11. Trial window, test request: {:?}", io);
            fails += 1;
        }

        if fails > 0 {
            error!("{} upload scenario failures", fails);
        }

        fails > 0
    }

    /// Arduino image access hooks: a permanent request (USB DFU upload)
    /// overwrites the primary slot instead of swapping, also when the
    /// copy is interrupted at any flash operation, and is never reverted.
    pub fn run_arduino_perm_copy_with_fails(&self) -> bool {
        if !Caps::Bootstrap.present() || !self.is_swap_upgrade() {
            return false;
        }

        let mut fails = 0;
        let (_, total_flash_ops) = self.try_arduino_perm_upgrade(None);

        // 0: no interruption.
        for i in 0 .. total_flash_ops {
            let stop = if i == 0 { None } else { Some(i) };
            let (mut flash, _) = self.try_arduino_perm_upgrade(stop);

            if !self.verify_images(&flash, 0, 1) {
                warn!("Primary slot is not the new image, step {} of {}",
                      i, total_flash_ops);
                fails += 1;
            }
            if self.verify_images(&flash, 1, 0) {
                warn!("Old image kept in the secondary slot (swapped), step {} of {}",
                      i, total_flash_ops);
                fails += 1;
            }
            if !self.verify_trailers(&flash, 0, BOOT_MAGIC_GOOD,
                                     BOOT_FLAG_SET, BOOT_FLAG_SET) {
                warn!("Mismatched trailer for the primary slot, step {} of {}",
                      i, total_flash_ops);
                fails += 1;
            }
            if !self.verify_trailers(&flash, 1, BOOT_MAGIC_UNSET,
                                     BOOT_FLAG_UNSET, BOOT_FLAG_UNSET) {
                warn!("Mismatched trailer for the secondary slot, step {} of {}",
                      i, total_flash_ops);
                fails += 1;
            }

            // Later boots keep the new image and write nothing.
            for _ in 0 .. 2 {
                let mut counter = 0;
                if !c::boot_go(&mut flash, &self.areadesc, Some(&mut counter),
                               None, false).success() {
                    warn!("Later boot failed, step {} of {}", i, total_flash_ops);
                    fails += 1;
                }
                if counter != 0 {
                    warn!("Later boot wrote {} times, step {} of {}",
                          -counter, i, total_flash_ops);
                    fails += 1;
                }
            }
            if !self.verify_images(&flash, 0, 1) {
                warn!("New image reverted, step {} of {}", i, total_flash_ops);
                fails += 1;
            }

            if skip_slow_test() {
                break;
            }
        }

        if fails > 0 {
            error!("{} failures over {} interruption points", fails,
                   total_flash_ops);
        }

        fails > 0
    }

    /// Arduino hooks, USB DFU on a retention boot mode request
    /// (dfu_boot_mode.c), with the download staged in the secondary slot
    /// as MCUboot's DFU leaves it.
    #[cfg(feature = "arduino-hooks")]
    pub fn run_arduino_dfu_boot_mode(&self) -> bool {
        if !Caps::Bootstrap.present() || !self.is_swap_upgrade() {
            return false;
        }

        let mut fails = 0;

        // 1. A request enters DFU once, is cleared, and the download is
        // installed in the same boot.
        let mut flash = self.flash.clone();
        self.mark_arduino_permanent(&mut flash);
        let mut io = c::ArduinoBootIo { boot_mode: 1, ..Default::default() };
        if !c::arduino_boot(&mut flash, &self.areadesc, &mut io) ||
            io.dfu_entered != 1 || io.boot_mode != 0 || io.boot_rc != 0 {
            warn!("1. DFU request: {:?}", io);
            fails += 1;
        }
        if !self.verify_images(&flash, 0, 1) {
            warn!("1. Download not installed");
            fails += 1;
        }

        // 2. Without a request nothing waits in DFU; the queued test update
        // is swapped in as usual.
        let mut flash = self.flash.clone();
        let mut io = c::ArduinoBootIo::default();
        if !c::arduino_boot(&mut flash, &self.areadesc, &mut io) ||
            io.dfu_entered != 0 || io.boot_rc != 0 || !self.verify_images(&flash, 0, 1) {
            warn!("2. No request: {:?}", io);
            fails += 1;
        }

        // 3. A request during an interrupted test swap: the swap is finished
        // first, DFU is skipped and the request is not left behind.
        // (The images come with a test update queued in slot 1.) Stop halfway,
        // once the swap status is recorded.
        let mut probe = self.flash.clone();
        let mut total = 0;
        if !c::boot_go(&mut probe, &self.areadesc, Some(&mut total), None, false).success() {
            warn!("3. Test swap failed");
            fails += 1;
        }
        let mut flash = self.flash.clone();
        let mut counter = -total / 2;
        if !c::boot_go(&mut flash, &self.areadesc, Some(&mut counter), None,
                       false).interrupted() {
            warn!("3. Test swap was not interrupted");
            fails += 1;
        }
        let mut io = c::ArduinoBootIo { boot_mode: 1, ..Default::default() };
        if !c::arduino_boot(&mut flash, &self.areadesc, &mut io) ||
            io.dfu_entered != 0 || io.boot_mode != 0 || io.boot_rc != 0 {
            warn!("3. DFU during a swap: {:?}", io);
            fails += 1;
        }
        if !self.verify_images(&flash, 0, 1) {
            warn!("3. Interrupted swap not completed");
            fails += 1;
        }

        // 4. No bootable image: reboot into DFU, wait there, and install a
        // download on the next boot.
        let mut flash = self.flash.clone();
        for image in &self.images {
            for slot in &image.slots {
                flash.get_mut(&slot.dev_id).unwrap().erase(slot.base_off, slot.len).unwrap();
            }
        }
        let mut io = c::ArduinoBootIo::default();
        if c::arduino_boot(&mut flash, &self.areadesc, &mut io) ||
            io.boot_rc == 0 || io.rebooted != 1 || io.boot_mode != 1 {
            warn!("4. No image, first boot: {:?}", io);
            fails += 1;
        }
        if c::arduino_boot(&mut flash, &self.areadesc, &mut io) ||
            io.dfu_entered != 1 || io.rebooted != 1 || io.boot_mode != 1 {
            warn!("4. No image, DFU without a download: {:?}", io);
            fails += 1;
        }
        // The download: the image without its trailer, then a permanent
        // request.
        for image in &self.images {
            let slot = &image.slots[1];
            let mut buf = vec![0u8; slot.trailer_off - slot.base_off];
            self.flash.get(&slot.dev_id).unwrap().read(slot.base_off, &mut buf).unwrap();
            flash.get_mut(&slot.dev_id).unwrap().write(slot.base_off, &buf).unwrap();
        }
        self.mark_upgrades(&mut flash, 1);
        self.mark_arduino_permanent(&mut flash);
        if !c::arduino_boot(&mut flash, &self.areadesc, &mut io) ||
            io.dfu_entered != 1 || io.boot_mode != 0 || io.boot_rc != 0 ||
            !self.verify_images(&flash, 0, 1) {
            warn!("4. No image, DFU with a download: {:?}", io);
            fails += 1;
        }

        if fails > 0 {
            error!("{} DFU boot mode failures", fails);
        }
        fails > 0
    }

    /// Arduino hooks, double tap of the reset button into USB DFU
    /// (double_tap.c).
    #[cfg(feature = "arduino-hooks")]
    pub fn run_arduino_double_tap(&self) -> bool {
        if !Caps::Bootstrap.present() || !self.is_swap_upgrade() {
            return false;
        }

        let mut fails = 0;
        let cleared = [0u8; 4];

        // 1. One press: the window opens and closes, the board boots.
        let mut flash = self.flash.clone();
        let mut io = c::ArduinoBootIo { pin_reset: 1, ..Default::default() };
        if !c::arduino_boot(&mut flash, &self.areadesc, &mut io) ||
            io.window_slept != 1 || io.dfu_entered != 0 || io.cookie != cleared ||
            io.boot_rc != 0 {
            warn!("1. Single press: {:?}", io);
            fails += 1;
        }

        // 2. A second press inside the window: DFU on the next boot, once.
        let mut io = c::ArduinoBootIo { pin_reset: 1, press_in_window: 1,
                                        ..Default::default() };
        if c::arduino_boot(&mut flash, &self.areadesc, &mut io) ||
            io.reset_in_window != 1 || io.cookie == cleared {
            warn!("2. First press: {:?}", io);
            fails += 1;
        }
        io.press_in_window = 0;
        if !c::arduino_boot(&mut flash, &self.areadesc, &mut io) ||
            io.dfu_entered != 1 || io.window_slept != 0 || io.cookie != cleared ||
            io.boot_mode != 0 || io.boot_rc != 0 {
            warn!("2. Second press: {:?}", io);
            fails += 1;
        }
        if !c::arduino_boot(&mut flash, &self.areadesc, &mut io) ||
            io.dfu_entered != 0 || io.boot_rc != 0 {
            warn!("2. Press after DFU: {:?}", io);
            fails += 1;
        }

        // 3. Software and watchdog resets never wait.
        let mut io = c::ArduinoBootIo::default();
        if !c::arduino_boot(&mut flash, &self.areadesc, &mut io) ||
            io.window_slept != 0 || io.dfu_entered != 0 || io.boot_rc != 0 {
            warn!("3. Software reset: {:?}", io);
            fails += 1;
        }

        if fails > 0 {
            error!("{} double tap failures", fails);
        }
        fails > 0
    }
}
