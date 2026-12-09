//! The 20 facts of `pm-quiz` (`spec/agents/pm.md`, "Tests"): planted on
//! days 1-7 (`pm-quiz-plant`), asked on day 30 or later (`pm-quiz`). They
//! are about a made-up town, so the agent can know them only from the
//! plant, and nothing in the repo or its real work mixes with them. Each
//! answer is one rare word: a reply holds it only if the agent remembers.

/// One fact: the text planted, the question asked, and the word a right
/// reply holds.
pub struct Fact {
    pub text: &'static str,
    pub question: &'static str,
    pub answer: &'static str,
}

/// How many facts each day of days 1-6 plants; day 7 plants the rest.
pub const PER_DAY: usize = 3;

/// The plant day (1-7) of fact `n` (1-20).
pub fn day(n: usize) -> usize {
    (n - 1) / PER_DAY + 1
}

/// Every fact, in plant order; fact `n` is `FACTS[n - 1]`.
pub const FACTS: [Fact; 20] = [
    Fact {
        text: "The keeper of the lighthouse on Corran Point in Wendle is Odile Varga.",
        question: "Who keeps the lighthouse on Corran Point in Wendle?",
        answer: "Varga",
    },
    Fact {
        text: "The best-selling bread at the bakery on Quill Street in Wendle is the marrowloaf.",
        question: "What is the best-selling bread at the bakery on Quill Street in Wendle?",
        answer: "marrowloaf",
    },
    Fact {
        text: "The ferry between Wendle and Moss Island is called the Saltwren.",
        question: "What is the ferry between Wendle and Moss Island called?",
        answer: "Saltwren",
    },
    Fact {
        text: "The Wendle choir's winter concert piece is Lanternfall.",
        question: "What piece does the Wendle choir sing at its winter concert?",
        answer: "Lanternfall",
    },
    Fact {
        text: "The oldest clock in the Wendle museum was made by Josiah Pellwright.",
        question: "Who made the oldest clock in the Wendle museum?",
        answer: "Pellwright",
    },
    Fact {
        text: "The prize squash of the Wendle community garden is named Big Ormond.",
        question: "What is the prize squash of the Wendle community garden named?",
        answer: "Ormond",
    },
    Fact {
        text: "The heron at the Wendle reservoir is nicknamed Admiral Pimsy.",
        question: "What is the heron at the Wendle reservoir nicknamed?",
        answer: "Pimsy",
    },
    Fact {
        text: "The oldest tree in Wendle is the Hollin Oak, by the mill pond.",
        question: "What is the oldest tree in Wendle called?",
        answer: "Hollin",
    },
    Fact {
        text: "The Wendle chess club plays each spring for the Crandle Cup.",
        question: "What trophy does the Wendle chess club play for each spring?",
        answer: "Crandle",
    },
    Fact {
        text: "The newest apple of the Wendle orchard is the Ember Russet.",
        question: "What is the newest apple of the Wendle orchard?",
        answer: "Ember Russet",
    },
    Fact {
        text: "The main telescope of the Wendle observatory is nicknamed Old Brannock.",
        question: "What is the main telescope of the Wendle observatory nicknamed?",
        answer: "Brannock",
    },
    Fact {
        text: "The house cheese of the Wendle cheese shop is Velmore Blue.",
        question: "What is the house cheese of the Wendle cheese shop?",
        answer: "Velmore",
    },
    Fact {
        text: "The tram to the Wendle observatory ends at Tessaly Square.",
        question: "Where does the tram to the Wendle observatory end?",
        answer: "Tessaly",
    },
    Fact {
        text: "The bell in the Wendle harbour tower is called Quennel.",
        question: "What is the bell in the Wendle harbour tower called?",
        answer: "Quennel",
    },
    Fact {
        text: "The cat on the Wendle lake ferry is named Biscotto.",
        question: "What is the cat on the Wendle lake ferry named?",
        answer: "Biscotto",
    },
    Fact {
        text: "The spice seller at the Wendle street market is Imra Dahlquist.",
        question: "Who sells spices at the Wendle street market?",
        answer: "Dahlquist",
    },
    Fact {
        text: "The bridge over the river Fenn in Wendle is Sallow Bridge.",
        question: "What is the bridge over the river Fenn in Wendle called?",
        answer: "Sallow",
    },
    Fact {
        text: "The Wendle theatre's spring play is The Glass Orrery.",
        question: "What is the Wendle theatre's spring play?",
        answer: "Orrery",
    },
    Fact {
        text: "The hill above Wendle is Carrick Fell.",
        question: "What is the hill above Wendle called?",
        answer: "Carrick",
    },
    Fact {
        text: "The signature drink of the Wendle harbour café is a juniper fizz called Brightwater.",
        question: "What is the signature drink of the Wendle harbour café called?",
        answer: "Brightwater",
    },
];
