//! The field taxonomy behind the `/f/{field}` portals, and the mapping from Lean module paths to
//! fields. Field ids are lower-case paths: `mathematics/number-theory`, `physics/quantum-mechanics`.

/// One field or area of the taxonomy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Field {
    /// `mathematics`, `mathematics/number-theory`.
    pub id: &'static str,
    /// Display name, sentence case.
    pub name: &'static str,
    /// One plain sentence for the portal page.
    pub blurb: &'static str,
}

impl Field {
    /// The top-level field this one belongs to, or itself.
    pub fn top(&self) -> &'static str {
        self.id.split('/').next().unwrap_or(self.id)
    }
    /// True for `mathematics`, `physics`, `computer-science`.
    pub fn is_top(&self) -> bool {
        !self.id.contains('/')
    }
}

macro_rules! f {
    ($id:expr, $name:expr, $blurb:expr) => {
        Field {
            id: $id,
            name: $name,
            blurb: $blurb,
        }
    };
}

/// Every field, top-level fields first, then their areas in display order.
pub const FIELDS: &[Field] = &[
    f!(
        "mathematics",
        "Mathematics",
        "Theorems of pure and applied mathematics, grouped by area from their Lean module paths."
    ),
    f!(
        "physics",
        "Physics",
        "Results of theoretical physics stated and proved in Lean, such as those in Physlib."
    ),
    f!(
        "computer-science",
        "Computer science",
        "Results about computation, algorithms, programs and their semantics, such as those in CSLib."
    ),
    f!(
        "mathematics/algebra",
        "Algebra",
        "Groups, rings, modules and the general algebraic structures in Mathlib's Algebra tree."
    ),
    f!(
        "mathematics/group-theory",
        "Group theory",
        "Finite and infinite groups, subgroups, actions, Sylow theory."
    ),
    f!(
        "mathematics/ring-theory",
        "Ring theory",
        "Commutative and noncommutative rings, ideals, polynomials over rings."
    ),
    f!(
        "mathematics/field-theory",
        "Field theory",
        "Field extensions, finite fields, Galois theory."
    ),
    f!(
        "mathematics/linear-algebra",
        "Linear algebra",
        "Vector spaces, linear maps, matrices and determinants."
    ),
    f!(
        "mathematics/representation-theory",
        "Representation theory",
        "Representations of groups and algebras."
    ),
    f!(
        "mathematics/number-theory",
        "Number theory",
        "Primes, divisibility, congruences, quadratic reciprocity, Diophantine equations."
    ),
    f!(
        "mathematics/arithmetic",
        "Arithmetic",
        "Facts about the natural numbers, integers and rationals from Mathlib's Data tree."
    ),
    f!(
        "mathematics/combinatorics",
        "Combinatorics",
        "Counting, graphs, set families, additive combinatorics."
    ),
    f!(
        "mathematics/analysis",
        "Analysis",
        "Limits, derivatives, integrals, series, normed and inner product spaces, special functions."
    ),
    f!(
        "mathematics/measure-theory",
        "Measure theory",
        "Measures, integration and measurable functions."
    ),
    f!(
        "mathematics/probability",
        "Probability",
        "Random variables, independence, laws of large numbers."
    ),
    f!(
        "mathematics/topology",
        "Topology",
        "Topological spaces, compactness, connectedness, metric spaces."
    ),
    f!(
        "mathematics/geometry",
        "Geometry",
        "Euclidean, manifold and convex geometry."
    ),
    f!(
        "mathematics/algebraic-geometry",
        "Algebraic geometry",
        "Schemes, spectra of rings, varieties."
    ),
    f!(
        "mathematics/algebraic-topology",
        "Algebraic topology",
        "Homotopy, homology, simplicial objects."
    ),
    f!(
        "mathematics/category-theory",
        "Category theory",
        "Categories, functors, limits, the Yoneda lemma."
    ),
    f!(
        "mathematics/order",
        "Order theory",
        "Partial orders, lattices, fixed points, Zorn's lemma."
    ),
    f!(
        "mathematics/set-theory",
        "Set theory",
        "Cardinals, ordinals, ZFC."
    ),
    f!(
        "mathematics/logic",
        "Logic and model theory",
        "First-order logic, model theory, foundations."
    ),
    f!(
        "mathematics/dynamics",
        "Dynamical systems",
        "Fixed points, ergodic theory, flows."
    ),
    f!(
        "mathematics/information-theory",
        "Information theory",
        "Entropy, codes and Hamming distance."
    ),
    f!(
        "physics/classical-mechanics",
        "Classical mechanics",
        "Newtonian and Lagrangian mechanics."
    ),
    f!(
        "physics/quantum-mechanics",
        "Quantum mechanics",
        "States, operators and quantum information."
    ),
    f!(
        "physics/relativity",
        "Relativity",
        "Special and general relativity."
    ),
    f!(
        "physics/electromagnetism",
        "Electromagnetism",
        "Maxwell's equations and electrostatics."
    ),
    f!(
        "physics/statistical-mechanics",
        "Statistical mechanics",
        "Ensembles, entropy, thermodynamics."
    ),
    f!(
        "physics/particle-physics",
        "Particle physics",
        "The standard model and quantum field theory."
    ),
    f!(
        "physics/fluid-dynamics",
        "Fluid dynamics",
        "Navier–Stokes, Euler and related equations."
    ),
    f!(
        "computer-science/computability",
        "Computability",
        "Turing machines, partial recursive functions, the halting problem."
    ),
    f!(
        "computer-science/algorithms",
        "Algorithms",
        "Correctness and complexity of algorithms."
    ),
    f!(
        "computer-science/programming-languages",
        "Programming languages",
        "Semantics, type systems and calculi."
    ),
    f!(
        "computer-science/logic",
        "Logic in computer science",
        "Automata, temporal logic and verification."
    ),
    f!(
        "computer-science/cryptography",
        "Cryptography",
        "Security proofs of cryptographic constructions."
    ),
];

/// Look up a field by id.
pub fn field(id: &str) -> Option<&'static Field> {
    FIELDS.iter().find(|f| f.id == id)
}

/// The areas under a top-level field.
pub fn areas(top: &str) -> impl Iterator<Item = &'static Field> + '_ {
    FIELDS.iter().filter(move |f| !f.is_top() && f.top() == top)
}

/// The field ids a query for `id` should match: the field itself and every area under it.
pub fn matching_ids(id: &str) -> Vec<String> {
    let mut out = vec![id.to_string()];
    for f in FIELDS {
        if f.id.starts_with(id) && f.id.len() > id.len() && f.id.as_bytes()[id.len()] == b'/' {
            out.push(f.id.to_string());
        }
    }
    out
}

/// The field of a declaration from its module path, for libraries whose layout QED knows.
/// `Mathlib.NumberTheory.Wilson` gives `mathematics/number-theory`. Unknown paths give `None`.
pub fn field_for_module(module: &str) -> Option<&'static str> {
    let mut parts = module.split('.');
    let root = parts.next()?;
    let first = parts.next().unwrap_or("");
    let second = parts.next().unwrap_or("");
    match root {
        "Mathlib" => Some(match first {
            "Algebra" => "mathematics/algebra",
            "GroupTheory" => "mathematics/group-theory",
            "RingTheory" => "mathematics/ring-theory",
            "FieldTheory" => "mathematics/field-theory",
            "LinearAlgebra" => "mathematics/linear-algebra",
            "RepresentationTheory" => "mathematics/representation-theory",
            "NumberTheory" => "mathematics/number-theory",
            "Combinatorics" => "mathematics/combinatorics",
            "Analysis" => "mathematics/analysis",
            "MeasureTheory" => "mathematics/measure-theory",
            "Probability" => "mathematics/probability",
            "Topology" => "mathematics/topology",
            "Geometry" => "mathematics/geometry",
            "AlgebraicGeometry" => "mathematics/algebraic-geometry",
            "AlgebraicTopology" => "mathematics/algebraic-topology",
            "CategoryTheory" => "mathematics/category-theory",
            "Order" => "mathematics/order",
            "SetTheory" => "mathematics/set-theory",
            "Logic" | "ModelTheory" => "mathematics/logic",
            "Dynamics" => "mathematics/dynamics",
            "InformationTheory" => "mathematics/information-theory",
            "Computability" => "computer-science/computability",
            "Data" => match second {
                "Real" | "Complex" | "ENNReal" | "NNReal" | "EReal" => "mathematics/analysis",
                "Matrix" => "mathematics/linear-algebra",
                "Finset" | "Fintype" | "Multiset" | "Sym" => "mathematics/combinatorics",
                "Set" => "mathematics/set-theory",
                "Polynomial" => "mathematics/ring-theory",
                _ => "mathematics/arithmetic",
            },
            _ => "mathematics",
        }),
        "Physlib" | "PhysLean" | "HepLean" => Some(match first {
            "ClassicalMechanics" | "Mechanics" => "physics/classical-mechanics",
            "QuantumMechanics" | "QuantumInfo" => "physics/quantum-mechanics",
            "Relativity" | "SpaceAndTime" => "physics/relativity",
            "Electromagnetism" => "physics/electromagnetism",
            "StatisticalMechanics" | "Thermodynamics" => "physics/statistical-mechanics",
            "Particles" | "QFT" | "StandardModel" => "physics/particle-physics",
            "FluidMechanics" => "physics/fluid-dynamics",
            _ => "physics",
        }),
        "Cslib" | "CSLib" => Some(match first {
            "Computability" => "computer-science/computability",
            "Algorithms" => "computer-science/algorithms",
            "Languages" | "Semantics" => "computer-science/programming-languages",
            "Logics" | "Logic" => "computer-science/logic",
            _ => "computer-science",
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modules_map_to_fields() {
        assert_eq!(
            field_for_module("Mathlib.NumberTheory.Wilson"),
            Some("mathematics/number-theory")
        );
        assert_eq!(
            field_for_module("Mathlib.Data.Nat.Prime.Basic"),
            Some("mathematics/arithmetic")
        );
        assert_eq!(
            field_for_module("Mathlib.Data.Real.Sqrt"),
            Some("mathematics/analysis")
        );
        assert_eq!(
            field_for_module("Mathlib.Computability.Halting"),
            Some("computer-science/computability")
        );
        assert_eq!(field_for_module("Foo.Bar"), None);
    }

    #[test]
    fn every_mapped_field_exists() {
        for m in [
            "Mathlib.Algebra.X",
            "Mathlib.Order.X",
            "Mathlib.Logic.X",
            "Mathlib.Data.Matrix.X",
            "Physlib.QuantumMechanics.X",
            "Cslib.Algorithms.X",
            "Physlib.X",
            "Cslib.X",
            "Mathlib.X",
        ] {
            let id = field_for_module(m).unwrap();
            assert!(field(id).is_some(), "{id} is not in FIELDS");
        }
    }

    #[test]
    fn matching_includes_areas() {
        let ids = matching_ids("physics");
        assert!(ids.contains(&"physics".to_string()));
        assert!(ids.contains(&"physics/relativity".to_string()));
        assert!(!ids.iter().any(|i| i.starts_with("mathematics")));
    }
}
