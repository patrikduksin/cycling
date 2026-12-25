// The web preview can show Today. Pairing and transfers require CoreBluetooth.
export async function* changes() { yield 0; }

export async function readDevice() {
  return {
    paired: false, again: false, sheet: false, connected: false, ready: false,
    status: 'Not Connected', ink: '-exact-secondary-label', failed: false,
    line: 'Bluetooth needs the iPhone app', rides: 'None yet', workout: 'None from the cloud',
  };
}

export const upload = readDevice;
async function unavailable() { throw new Error('Bluetooth needs the iPhone app'); }
export {
  unavailable as readRides, unavailable as readWorkout, unavailable as readWifi,
  unavailable as look, unavailable as unpair, unavailable as pass, unavailable as hold,
  unavailable as cloud, unavailable as scan, unavailable as joinNetwork,
  unavailable as forget, unavailable as downloadFit,
};
