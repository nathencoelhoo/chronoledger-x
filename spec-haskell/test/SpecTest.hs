module Main (main) where

import Control.Monad (unless)
import Data.Either (isRight)
import Data.List (isInfixOf)
import Data.List.NonEmpty (NonEmpty (..))
import qualified Data.Map.Strict as Map
import Data.Maybe (fromMaybe)
import Data.Word (Word64)
import System.Directory (createDirectoryIfMissing)
import System.Environment (lookupEnv)
import System.Exit (exitFailure)
import System.FilePath ((</>))
import Test.QuickCheck

import ChronoLedger.Spec
import ChronoLedger.Vectors (renderVectors)

--------------------------------------------------------------------------------
-- Helpers and generators

dr, cr :: Word64 -> Integer -> RawPosting
dr a = RawPosting (AccountId a) Debit
cr a = RawPosting (AccountId a) Credit

type OpSpec = (ValidTime, [RawPosting])

accounts :: [AccountId]
accounts = map AccountId [1 .. 6]

maxTT :: TransactionTime
maxTT = TransactionTime maxBound

genAccount :: Gen AccountId
genAccount = AccountId . fromIntegral <$> choose (1 :: Int, 6)

genSmallAmount :: Gen Integer
genSmallAmount = choose (1, 1000)

-- | Mostly small, sometimes ~2^107, sometimes within 3 of i128Max.
genAnyAmount :: Gen Integer
genAnyAmount =
  frequency
    [ (8, genSmallAmount)
    , (1, (\k -> 2 ^ (100 :: Int) * k) <$> choose (1, 1000))
    , (1, (i128Max -) <$> choose (0, 3))
    ]

genBalanced :: Gen Integer -> Gen [RawPosting]
genBalanced genAmt = do
  n <- choose (1, 4 :: Int)
  fmap concat . vectorOf n $ do
    d <- genAccount
    c <- genAccount
    a <- genAmt
    pure [RawPosting d Debit a, RawPosting c Credit a]

genTransfer :: Gen Transfer
genTransfer = do
  d <- genAccount
  c <- genAccount
  a <- genAnyAmount
  pure (Transfer d c (fromMaybe (error "amount generator out of range") (mkPosAmount a)))

genOps :: Gen Integer -> Gen [OpSpec]
genOps genAmt = do
  n <- choose (0, 25)
  vectorOf n ((,) <$> (ValidTime <$> choose (0, 50)) <*> genBalanced genAmt)

genCut :: Gen (ValidTime, TransactionTime)
genCut = (,) <$> (ValidTime <$> choose (0, 60)) <*> (TransactionTime <$> choose (0, 40))

-- | Apply ops out of order (arbitrary valid times) with transaction times
-- @base + 1, base + 2, ...@. Rejected ops are skipped.
applyOps :: Word64 -> Ledger -> [OpSpec] -> Ledger
applyOps base l0 ops = foldl step l0 (zip [1 ..] ops)
  where
    step l (i, (vt, raw)) = case mkTransaction raw of
      Left _ -> l
      Right tx -> either (const l) id (appendTx vt (TransactionTime (base + i)) tx l)

buildLedger :: [OpSpec] -> Ledger
buildLedger = applyOps 0 emptyLedger

toRaw :: Posting -> RawPosting
toRaw (Posting a s n) = RawPosting a s (unPosAmount n)

flipRaw :: RawPosting -> RawPosting
flipRaw (RawPosting a s n) = RawPosting a (flipSide s) n

signed :: Posting -> Integer
signed (Posting _ Debit n) = unPosAmount n
signed (Posting _ Credit n) = negate (unPosAmount n)

netOf :: [RawPosting] -> Map.Map AccountId Integer
netOf rps =
  Map.filter (/= 0) . Map.fromListWith (+) $
    [ (a, if s == Debit then n else negate n) | RawPosting a s n <- rps ]

grossOf :: [RawPosting] -> Map.Map AccountId Integer
grossOf rps = Map.fromListWith (+) [(a, n) | RawPosting a _ n <- rps]

--------------------------------------------------------------------------------
-- Properties

-- | Conservation of money: at every bi-temporal cut of a ledger built from
-- arbitrary out-of-order backdated transactions, all balances sum to zero and
-- every balance fits in i128.
prop_conservation :: Property
prop_conservation =
  forAll (genOps genAnyAmount) $ \ops ->
    forAll genCut $ \(vt, tt) ->
      let l = buildLedger ops
          tb = trialBalance vt tt l
       in totalAt vt tt l === 0
            .&&. all (\b -> abs (unAmount b) <= i128Max) (Map.elems tb)

prop_trial_balance_agrees :: Property
prop_trial_balance_agrees =
  forAll (genOps genAnyAmount) $ \ops ->
    forAll genCut $ \(vt, tt) ->
      let l = buildLedger ops
          tb = trialBalance vt tt l
       in conjoin [Map.lookup a tb === Just (balanceAt a vt tt l) | a <- ledgerAccounts l]

-- | Transactions assembled from transfers cannot be unbalanced.
prop_transfers_balanced :: Property
prop_transfers_balanced =
  forAll (choose (1, 5 :: Int)) $ \n ->
    forAll (vectorOf n genTransfer) $ \ts -> case ts of
      [] -> property False
      (t : rest) ->
        sum (map signed (txPostings (transferTx (t :| rest)))) === 0

-- | Validation + decomposition preserves each account's net position and
-- gross volume.
prop_decomposition_preserves :: Property
prop_decomposition_preserves =
  forAll (genBalanced genAnyAmount) $ \raw -> case mkTransaction raw of
    Left e -> counterexample ("unexpected rejection: " ++ show e) False
    Right tx ->
      let out = map toRaw (txPostings tx)
       in netOf out === netOf raw .&&. grossOf out === grossOf raw

prop_unbalanced_rejected :: Property
prop_unbalanced_rejected =
  forAll (genBalanced genAnyAmount) $ \raw -> case raw of
    RawPosting a s n : rest ->
      let n' = if n > 1 then n - 1 else n + 1
       in mkTransaction (RawPosting a s n' : rest) === Left Unbalanced
    [] -> counterexample "generator produced no postings" False

prop_validation_cases :: Property
prop_validation_cases =
  once . conjoin $
    [ mkTransaction [] === Left TooFewPostings
    , mkTransaction [dr 1 5] === Left TooFewPostings
    , mkTransaction [dr 1 0, cr 2 0] === Left NonPositiveAmount
    , mkTransaction [dr 1 (-5), cr 2 (-5)] === Left NonPositiveAmount
    , mkTransaction [dr 1 (i128Max + 1), cr 2 (i128Max + 1)] === Left AmountOutOfRange
    , mkTransaction [dr 1 10, cr 2 9] === Left Unbalanced
    , mkTransaction [dr 1 10, dr 2 10] === Left Unbalanced
    , isRight (mkTransaction [dr 1 i128Max, cr 2 i128Max]) === True
    , isRight (mkTransaction [dr 1 10, cr 1 4, cr 2 6]) === True
    ]

-- | Commutativity: with every entry recorded, balances at any valid time do
-- not depend on the order in which (backdated) transactions arrived.
prop_order_independent :: Property
prop_order_independent =
  forAll (genOps genSmallAmount) $ \ops ->
    forAll (shuffle ops) $ \ops' ->
      forAll genCut $ \(vt, _) ->
        let l1 = buildLedger ops
            l2 = buildLedger ops'
         in conjoin [balanceAt a vt maxTT l1 === balanceAt a vt maxTT l2 | a <- accounts]

-- | The past, as it was known, is immutable: appending later-recorded
-- transactions (arbitrarily backdated) never changes any balance queried at
-- an earlier transaction time.
prop_past_is_immutable :: Property
prop_past_is_immutable =
  forAll (genOps genAnyAmount) $ \ops1 ->
    forAll (genOps genAnyAmount) $ \ops2 ->
      forAll genCut $ \(vt, tt0) ->
        let base = 30
            tt = min tt0 (TransactionTime base)
            l1 = applyOps 0 emptyLedger ops1
            l2 = applyOps base l1 ops2
         in conjoin [balanceAt a vt tt l1 === balanceAt a vt tt l2 | a <- accounts]

-- | A transaction followed by its mirror image (even backdated to the same
-- valid time) leaves every final balance unchanged.
prop_reversal_neutral :: Property
prop_reversal_neutral =
  forAll (genOps genSmallAmount) $ \ops ->
    forAll (genBalanced genSmallAmount) $ \raw ->
      forAll genCut $ \(vt, _) ->
        let l0 = buildLedger ops
            l1 = applyOps 100 l0 [(ValidTime 7, raw), (ValidTime 7, map flipRaw raw)]
         in conjoin [balanceAt a vt maxTT l1 === balanceAt a vt maxTT l0 | a <- accounts]

prop_tx_time_regression :: Property
prop_tx_time_regression =
  forAll (genBalanced genSmallAmount) $ \raw -> case mkTransaction raw of
    Left e -> counterexample (show e) False
    Right tx -> case appendTx (ValidTime 1) (TransactionTime 10) tx emptyLedger of
      Left e -> counterexample (show e) False
      Right l1 ->
        conjoin
          [ appendTx (ValidTime 1) (TransactionTime 9) tx l1 === Left TxTimeRegression
          , property (isRight (appendTx (ValidTime 1) (TransactionTime 10) tx l1))
          , property (isRight (appendTx (ValidTime 0) (TransactionTime 11) tx l1))
          ]

-- | Gross-volume bound: pushing an account past i128 is rejected atomically.
prop_gross_overflow :: Property
prop_gross_overflow =
  once $
    case (mkTransaction [dr 1 i128Max, cr 2 i128Max], mkTransaction [dr 1 1, cr 3 1]) of
      (Right t1, Right t2) -> case appendTx (ValidTime 1) (TransactionTime 1) t1 emptyLedger of
        Left e -> counterexample (show e) False
        Right l1 ->
          conjoin
            [ appendTx (ValidTime 2) (TransactionTime 2) t2 l1 === Left (GrossOverflow (AccountId 1))
            , unAmount (balanceAt (AccountId 1) (ValidTime 9) (TransactionTime 9) l1) === i128Max
            , unAmount (balanceAt (AccountId 2) (ValidTime 9) (TransactionTime 9) l1) === negate i128Max
            , grossVolume (AccountId 3) l1 === 0
            ]
      _ -> counterexample "fixture transactions rejected" False

-- | Worked bi-temporal example: a backdated correction is invisible to
-- queries made "as of" before it was recorded.
prop_bitemporal_example :: Property
prop_bitemporal_example =
  once $
    case (mkTransaction [dr 1 100, cr 2 100], mkTransaction [dr 1 50, cr 3 50]) of
      (Right t1, Right t2) ->
        case appendTx (ValidTime 10) (TransactionTime 1) t1 emptyLedger
          >>= appendTx (ValidTime 3) (TransactionTime 5) t2 of
          Left e -> counterexample (show e) False
          Right l ->
            let b vt tt = unAmount (balanceAt (AccountId 1) (ValidTime vt) (TransactionTime tt) l)
             in conjoin [b 5 4 === 0, b 5 5 === 50, b 10 4 === 100, b 10 5 === 150, b 2 9 === 0]
      _ -> counterexample "fixture transactions rejected" False

prop_vectors_cover_all_outcomes :: Property
prop_vectors_cover_all_outcomes =
  once . conjoin $
    [ counterexample ("vectors missing " ++ s) (s `isInfixOf` renderVectors)
    | s <-
        [ "\"expect\":\"ok\""
        , "err:gross_overflow"
        , "err:tx_time_regression"
        , "err:unbalanced"
        , "err:non_positive_amount"
        , "err:amount_out_of_range"
        , "err:too_few_postings"
        ]
    ]

--------------------------------------------------------------------------------
-- Runner

run :: Testable p => String -> Int -> p -> IO Bool
run name n p = do
  putStrLn ("== " ++ name)
  isSuccess <$> quickCheckWithResult stdArgs {maxSuccess = n} p

main :: IO ()
main = do
  results <-
    sequence
      [ run "conservation of money (out-of-order, backdated)" 1000 prop_conservation
      , run "trialBalance agrees with balanceAt" 500 prop_trial_balance_agrees
      , run "transfer-built transactions are balanced" 500 prop_transfers_balanced
      , run "decomposition preserves net and gross" 500 prop_decomposition_preserves
      , run "unbalanced postings rejected" 500 prop_unbalanced_rejected
      , run "validation edge cases" 1 prop_validation_cases
      , run "valid-time order independence" 500 prop_order_independent
      , run "past-as-known is immutable" 500 prop_past_is_immutable
      , run "reversal is neutral" 500 prop_reversal_neutral
      , run "transaction-time regression rejected" 200 prop_tx_time_regression
      , run "gross-volume overflow rejected" 1 prop_gross_overflow
      , run "bi-temporal worked example" 1 prop_bitemporal_example
      , run "vectors cover every outcome" 1 prop_vectors_cover_all_outcomes
      ]
  unless (and results) exitFailure
  dir <- fromMaybe "../test-vectors" <$> lookupEnv "CHRONOLEDGER_VECTORS_DIR"
  createDirectoryIfMissing True dir
  writeFile (dir </> "ledger_vectors.json") renderVectors
  putStrLn ("wrote " ++ (dir </> "ledger_vectors.json"))
