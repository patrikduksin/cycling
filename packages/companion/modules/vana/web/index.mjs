// The web preview can show Today. Pairing and transfers require CoreBluetooth.
export async function* changes() { yield 0; }

export async function readDevice() {
  return {
    paired: false, again: false, sheet: false, connected: false, ready: false,
    connection: 'disconnected', failed: false,
    line: 'Bluetooth needs the iPhone app', rides: 'None yet', rider: '', expired: false,
  };
}

export async function signIn() { throw new Error('Sign in with the iPhone app'); }
export const signOut = readDevice;
export const upload = readDevice;
async function unavailable() { throw new Error('Bluetooth needs the iPhone app'); }
export {
  unavailable as readRides, unavailable as readWorkout, unavailable as readWifi,
  unavailable as look, unavailable as unpair, unavailable as pass, unavailable as hold,
  unavailable as scan, unavailable as joinNetwork,
  unavailable as forget, unavailable as downloadFit,
};
