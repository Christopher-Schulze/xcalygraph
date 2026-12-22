/** @typedef {import("./disk").Disk} Disk */

/**
 * Reads a disk.
 * @param {Disk} disk
 * @param {(string|Label)} [label]
 */
export function read(disk, label = "") {
  return disk.open(label);
}

export class Drive {
  mount() {
    return this;
  }

  /** @returns {Disk} */
  current() {
    return this.disks[0];
  }

  spare() {
    const drive = new Drive();
    return drive;
  }
}
