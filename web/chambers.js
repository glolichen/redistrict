// Seats in each state's legislative chambers, for the note beside the
// district count. From Wikipedia's "List of United States state
// legislatures" (NCSL figures, December 2026).

// Upper house, then lower house.
const SEATS = {
  AL: [35, 105], AK: [20, 40], AZ: [30, 60], AR: [35, 100], CA: [40, 80], CO: [35, 65],
  CT: [36, 151], DE: [21, 41], FL: [40, 120], GA: [56, 180], HI: [25, 51], ID: [35, 70],
  IL: [59, 118], IN: [50, 100], IA: [50, 100], KS: [40, 125], KY: [38, 100], LA: [39, 105],
  ME: [35, 151], MD: [47, 141], MA: [40, 160], MI: [38, 110], MN: [67, 134], MS: [52, 122],
  MO: [34, 163], MT: [50, 100], NV: [21, 42], NH: [24, 400], NJ: [40, 80], NM: [42, 70],
  NY: [63, 150], NC: [50, 120], ND: [47, 94], OH: [33, 99], OK: [48, 101], OR: [30, 60],
  PA: [50, 203], RI: [38, 75], SC: [46, 124], SD: [35, 70], TN: [33, 99], TX: [31, 150],
  UT: [29, 75], VT: [30, 150], VA: [40, 100], WA: [49, 98], WV: [34, 100], WI: [33, 99],
  WY: [31, 62],
};

// Lower houses not called the House of Representatives.
const LOWER = {
  CA: "State Assembly", NV: "Assembly", NJ: "General Assembly", NY: "State Assembly",
  WI: "State Assembly", MD: "House of Delegates", VA: "House of Delegates", WV: "House of Delegates",
};

// Places whose chambers are not a senate and a house elected from districts.
const OTHER = {
  NE: [["Legislature", "49 seats, in a single chamber."]],
  DC: [["Council", "13 members, 8 of them elected from wards."]],
  PR: [
    ["Senate", "28 seats, 16 of them elected from 8 districts."],
    ["House of Representatives", "53 seats, 40 of them elected from districts."],
  ],
};

/** The chambers of one state, each as [name, what to say about it]. */
export function chambers(code) {
  if (OTHER[code]) return OTHER[code];
  const [upper, lower] = SEATS[code] ?? [];
  if (!upper) return [];
  return [
    ["State Senate", `${upper} seats.`],
    [LOWER[code] ?? "House of Representatives", `${lower} seats.`],
  ];
}
