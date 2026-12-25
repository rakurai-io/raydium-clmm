use anchor_lang::AccountDeserialize;
use anyhow::Result;
use raydium_clmm::libraries::fixed_point_64;
use raydium_clmm::libraries::*;
use raydium_clmm::states::*;
use solana_client::rpc_client::RpcClient;
use solana_sdk::program_pack::Pack;
use solana_sdk::{account::Account, pubkey::Pubkey};
use spl_token_2022::{
    extension::{
        confidential_transfer::{ConfidentialTransferAccount, ConfidentialTransferMint},
        cpi_guard::CpiGuard,
        default_account_state::DefaultAccountState,
        immutable_owner::ImmutableOwner,
        interest_bearing_mint::InterestBearingConfig,
        memo_transfer::MemoTransfer,
        mint_close_authority::MintCloseAuthority,
        non_transferable::{NonTransferable, NonTransferableAccount},
        permanent_delegate::PermanentDelegate,
        transfer_fee::{TransferFeeAmount, TransferFeeConfig, MAX_FEE_BASIS_POINTS},
        BaseState, BaseStateWithExtensions, ExtensionType, StateWithExtensions,
    },
    state::Mint,
};
use std::collections::VecDeque;
use std::ops::{DerefMut, Mul, Neg};

pub fn deserialize_anchor_account<T: AccountDeserialize>(account: &Account) -> Result<T> {
    let mut data: &[u8] = &account.data;
    T::try_deserialize(&mut data).map_err(Into::into)
}

#[derive(Debug)]
pub enum ExtensionStruct {
    ConfidentialTransferAccount(ConfidentialTransferAccount),
    ConfidentialTransferMint(ConfidentialTransferMint),
    CpiGuard(CpiGuard),
    DefaultAccountState(DefaultAccountState),
    ImmutableOwner(ImmutableOwner),
    InterestBearingConfig(InterestBearingConfig),
    MemoTransfer(MemoTransfer),
    MintCloseAuthority(MintCloseAuthority),
    NonTransferable(NonTransferable),
    NonTransferableAccount(NonTransferableAccount),
    PermanentDelegate(PermanentDelegate),
    TransferFeeConfig(TransferFeeConfig),
    TransferFeeAmount(TransferFeeAmount),
}

#[derive(Debug)]
pub struct TransferFeeInfo {
    pub mint: Pubkey,
    pub owner: Pubkey,
    pub transfer_fee: u64,
}

pub fn amount_with_slippage(amount: u64, slippage: f64, round_up: bool) -> u64 {
    if round_up {
        (amount as f64).mul(1_f64 + slippage).ceil() as u64
    } else {
        (amount as f64).mul(1_f64 - slippage).floor() as u64
    }
}

pub fn get_pool_mints_inverse_fee(
    rpc_client: &RpcClient,
    token_mint_0: Pubkey,
    token_mint_1: Pubkey,
    post_fee_amount_0: u64,
    post_fee_amount_1: u64,
) -> (TransferFeeInfo, TransferFeeInfo) {
    let load_accounts = vec![token_mint_0, token_mint_1];
    let rsps = rpc_client.get_multiple_accounts(&load_accounts).unwrap();
    let epoch = rpc_client.get_epoch_info().unwrap().epoch;
    let mint0_account = rsps[0].clone().ok_or("load mint0 rps error!").unwrap();
    let mint1_account = rsps[1].clone().ok_or("load mint0 rps error!").unwrap();
    let mint0_state = StateWithExtensions::<Mint>::unpack(&mint0_account.data).unwrap();
    let mint1_state = StateWithExtensions::<Mint>::unpack(&mint1_account.data).unwrap();
    (
        TransferFeeInfo {
            mint: token_mint_0,
            owner: mint0_account.owner,
            transfer_fee: get_transfer_inverse_fee(&mint0_state, post_fee_amount_0, epoch),
        },
        TransferFeeInfo {
            mint: token_mint_1,
            owner: mint1_account.owner,
            transfer_fee: get_transfer_inverse_fee(&mint1_state, post_fee_amount_1, epoch),
        },
    )
}

pub fn get_pool_mints_transfer_fee(
    rpc_client: &RpcClient,
    token_mint_0: Pubkey,
    token_mint_1: Pubkey,
    pre_fee_amount_0: u64,
    pre_fee_amount_1: u64,
) -> (TransferFeeInfo, TransferFeeInfo) {
    let load_accounts = vec![token_mint_0, token_mint_1];
    let rsps = rpc_client.get_multiple_accounts(&load_accounts).unwrap();
    let epoch = rpc_client.get_epoch_info().unwrap().epoch;
    let mint0_account = rsps[0].clone().ok_or("load mint0 rps error!").unwrap();
    let mint1_account = rsps[1].clone().ok_or("load mint0 rps error!").unwrap();
    let mint0_state = StateWithExtensions::<Mint>::unpack(&mint0_account.data).unwrap();
    let mint1_state = StateWithExtensions::<Mint>::unpack(&mint1_account.data).unwrap();
    (
        TransferFeeInfo {
            mint: token_mint_0,
            owner: mint0_account.owner,
            transfer_fee: get_transfer_fee(&mint0_state, epoch, pre_fee_amount_0),
        },
        TransferFeeInfo {
            mint: token_mint_1,
            owner: mint1_account.owner,
            transfer_fee: get_transfer_fee(&mint1_state, epoch, pre_fee_amount_1),
        },
    )
}

/// Calculate the fee for output amount
pub fn get_transfer_inverse_fee<'data, S: BaseState + Pack>(
    account_state: &StateWithExtensions<'data, S>,
    epoch: u64,
    post_fee_amount: u64,
) -> u64 {
    let fee = if let Ok(transfer_fee_config) = account_state.get_extension::<TransferFeeConfig>() {
        let transfer_fee = transfer_fee_config.get_epoch_fee(epoch);
        if u16::from(transfer_fee.transfer_fee_basis_points) == MAX_FEE_BASIS_POINTS {
            u64::from(transfer_fee.maximum_fee)
        } else {
            transfer_fee_config
                .calculate_inverse_epoch_fee(epoch, post_fee_amount)
                .unwrap()
        }
    } else {
        0
    };
    fee
}

/// Calculate the fee for input amount
pub fn get_transfer_fee<'data, S: BaseState + Pack>(
    account_state: &StateWithExtensions<'data, S>,
    epoch: u64,
    pre_fee_amount: u64,
) -> u64 {
    let fee = if let Ok(transfer_fee_config) = account_state.get_extension::<TransferFeeConfig>() {
        transfer_fee_config
            .calculate_epoch_fee(epoch, pre_fee_amount)
            .unwrap()
    } else {
        0
    };
    fee
}

pub fn get_account_extensions<'data, S: BaseState + Pack>(
    account_state: &StateWithExtensions<'data, S>,
) -> Vec<ExtensionStruct> {
    let mut extensions: Vec<ExtensionStruct> = Vec::new();
    let extension_types = account_state.get_extension_types().unwrap();
    println!("extension_types:{:?}", extension_types);
    for extension_type in extension_types {
        match extension_type {
            ExtensionType::ConfidentialTransferAccount => {
                let extension = account_state
                    .get_extension::<ConfidentialTransferAccount>()
                    .unwrap();
                extensions.push(ExtensionStruct::ConfidentialTransferAccount(*extension));
            }
            ExtensionType::ConfidentialTransferMint => {
                let extension = account_state
                    .get_extension::<ConfidentialTransferMint>()
                    .unwrap();
                extensions.push(ExtensionStruct::ConfidentialTransferMint(*extension));
            }
            ExtensionType::CpiGuard => {
                let extension = account_state.get_extension::<CpiGuard>().unwrap();
                extensions.push(ExtensionStruct::CpiGuard(*extension));
            }
            ExtensionType::DefaultAccountState => {
                let extension = account_state
                    .get_extension::<DefaultAccountState>()
                    .unwrap();
                extensions.push(ExtensionStruct::DefaultAccountState(*extension));
            }
            ExtensionType::ImmutableOwner => {
                let extension = account_state.get_extension::<ImmutableOwner>().unwrap();
                extensions.push(ExtensionStruct::ImmutableOwner(*extension));
            }
            ExtensionType::InterestBearingConfig => {
                let extension = account_state
                    .get_extension::<InterestBearingConfig>()
                    .unwrap();
                extensions.push(ExtensionStruct::InterestBearingConfig(*extension));
            }
            ExtensionType::MemoTransfer => {
                let extension = account_state.get_extension::<MemoTransfer>().unwrap();
                extensions.push(ExtensionStruct::MemoTransfer(*extension));
            }
            ExtensionType::MintCloseAuthority => {
                let extension = account_state.get_extension::<MintCloseAuthority>().unwrap();
                extensions.push(ExtensionStruct::MintCloseAuthority(*extension));
            }
            ExtensionType::NonTransferable => {
                let extension = account_state.get_extension::<NonTransferable>().unwrap();
                extensions.push(ExtensionStruct::NonTransferable(*extension));
            }
            ExtensionType::NonTransferableAccount => {
                let extension = account_state
                    .get_extension::<NonTransferableAccount>()
                    .unwrap();
                extensions.push(ExtensionStruct::NonTransferableAccount(*extension));
            }
            ExtensionType::PermanentDelegate => {
                let extension = account_state.get_extension::<PermanentDelegate>().unwrap();
                extensions.push(ExtensionStruct::PermanentDelegate(*extension));
            }
            ExtensionType::TransferFeeConfig => {
                let extension = account_state.get_extension::<TransferFeeConfig>().unwrap();
                extensions.push(ExtensionStruct::TransferFeeConfig(*extension));
            }
            ExtensionType::TransferFeeAmount => {
                let extension = account_state.get_extension::<TransferFeeAmount>().unwrap();
                extensions.push(ExtensionStruct::TransferFeeAmount(*extension));
            }
            _ => {
                println!("unkonwn extension:{:#?}", extension_type);
            }
        }
    }
    extensions
}

pub const Q_RATIO: f64 = 1.0001;

pub fn tick_to_price(tick: i32) -> f64 {
    Q_RATIO.powi(tick)
}

pub fn price_to_tick(price: f64) -> i32 {
    price.log(Q_RATIO) as i32
}

pub fn tick_to_sqrt_price(tick: i32) -> f64 {
    Q_RATIO.powi(tick).sqrt()
}

pub fn tick_with_spacing(tick: i32, tick_spacing: i32) -> i32 {
    let mut compressed = tick / tick_spacing;
    if tick < 0 && tick % tick_spacing != 0 {
        compressed -= 1; // round towards negative infinity
    }
    compressed * tick_spacing
}

pub fn multipler(decimals: u8) -> f64 {
    (10_i32).checked_pow(decimals.try_into().unwrap()).unwrap() as f64
}

pub fn price_to_x64(price: f64) -> u128 {
    (price * fixed_point_64::Q64 as f64) as u128
}

pub fn from_x64_price(price: u128) -> f64 {
    price as f64 / fixed_point_64::Q64 as f64
}

pub fn price_to_sqrt_price_x64(price: f64, decimals_0: u8, decimals_1: u8) -> u128 {
    let price_with_decimals = price * multipler(decimals_1) / multipler(decimals_0);
    price_to_x64(price_with_decimals.sqrt())
}

pub fn sqrt_price_x64_to_price(price: u128, decimals_0: u8, decimals_1: u8) -> f64 {
    from_x64_price(price).powi(2) * multipler(decimals_0) / multipler(decimals_1)
}

// the top level state of the swap, the results of which are recorded in storage at the end
#[derive(Debug)]
pub struct SwapState {
    // the amount remaining to be swapped in/out of the input/output asset
    pub amount_specified_remaining: u64,
    // the amount already swapped out/in of the output/input asset
    pub amount_calculated: u64,
    // current sqrt(price)
    pub sqrt_price_x64: u128,
    // the tick associated with the current price
    pub tick: i32,
    // the current liquidity in range
    pub liquidity: u128,
}
#[derive(Default)]
struct StepComputations {
    // the price at the beginning of the step
    sqrt_price_start_x64: u128,
    // the next tick to swap to from the current tick in the swap direction
    tick_next: i32,
    // whether tick_next is initialized or not
    initialized: bool,
    // sqrt(price) for the next tick (1/0)
    sqrt_price_next_x64: u128,
    // how much is being swapped in in this step
    amount_in: u64,
    // how much is being swapped out
    amount_out: u64,
    // how much fee is being paid in
    fee_amount: u64,
}

pub fn get_out_put_amount_and_remaining_accounts(
    input_amount: u64,
    sqrt_price_limit_x64: Option<u128>,
    zero_for_one: bool,
    is_base_input: bool,
    pool_config: &AmmConfig,
    pool_state: &PoolState,
    tickarray_bitmap_extension: &TickArrayBitmapExtension,
    tick_arrays: &mut VecDeque<TickArrayState>,
) -> Result<(u64, VecDeque<i32>), &'static str> {
    let (is_pool_current_tick_array, current_valid_tick_array_start_index) = pool_state
        .get_first_initialized_tick_array(&Some(*tickarray_bitmap_extension), zero_for_one)
        .unwrap();

    let (amount_calculated, tick_array_start_index_vec) = swap_compute(
        zero_for_one,
        is_base_input,
        is_pool_current_tick_array,
        pool_config.trade_fee_rate,
        input_amount,
        current_valid_tick_array_start_index,
        sqrt_price_limit_x64.unwrap_or(0),
        pool_state,
        tickarray_bitmap_extension,
        tick_arrays,
    )?;
    println!("tick_array_start_index:{:?}", tick_array_start_index_vec);

    Ok((amount_calculated, tick_array_start_index_vec))
}

fn swap_compute(
    zero_for_one: bool,
    is_base_input: bool,
    is_pool_current_tick_array: bool,
    fee: u32,
    amount_specified: u64,
    current_valid_tick_array_start_index: i32,
    sqrt_price_limit_x64: u128,
    pool_state: &PoolState,
    tickarray_bitmap_extension: &TickArrayBitmapExtension,
    tick_arrays: &mut VecDeque<TickArrayState>,
) -> Result<(u64, VecDeque<i32>), &'static str> {
    if amount_specified == 0 {
        return Result::Err("amountSpecified must not be 0");
    }
    let sqrt_price_limit_x64 = if sqrt_price_limit_x64 == 0 {
        if zero_for_one {
            tick_math::MIN_SQRT_PRICE_X64 + 1
        } else {
            tick_math::MAX_SQRT_PRICE_X64 - 1
        }
    } else {
        sqrt_price_limit_x64
    };
    if zero_for_one {
        if sqrt_price_limit_x64 < tick_math::MIN_SQRT_PRICE_X64 {
            return Result::Err("sqrt_price_limit_x64 must greater than MIN_SQRT_PRICE_X64");
        }
        if sqrt_price_limit_x64 >= pool_state.sqrt_price_x64 {
            return Result::Err("sqrt_price_limit_x64 must smaller than current");
        }
    } else {
        if sqrt_price_limit_x64 > tick_math::MAX_SQRT_PRICE_X64 {
            return Result::Err("sqrt_price_limit_x64 must smaller than MAX_SQRT_PRICE_X64");
        }
        if sqrt_price_limit_x64 <= pool_state.sqrt_price_x64 {
            return Result::Err("sqrt_price_limit_x64 must greater than current");
        }
    }
    let mut tick_match_current_tick_array = is_pool_current_tick_array;

    let mut state = SwapState {
        amount_specified_remaining: amount_specified,
        amount_calculated: 0,
        sqrt_price_x64: pool_state.sqrt_price_x64,
        tick: pool_state.tick_current,
        liquidity: pool_state.liquidity,
    };

    let mut tick_array_current = tick_arrays.pop_front().unwrap();
    if tick_array_current.start_tick_index != current_valid_tick_array_start_index {
        return Result::Err("tick array start tick index does not match");
    }
    let mut tick_array_start_index_vec = VecDeque::new();
    tick_array_start_index_vec.push_back(tick_array_current.start_tick_index);
    let mut loop_count = 0;
    // loop across ticks until input liquidity is consumed, or the limit price is reached
    while state.amount_specified_remaining != 0
        && state.sqrt_price_x64 != sqrt_price_limit_x64
        && state.tick < tick_math::MAX_TICK
        && state.tick > tick_math::MIN_TICK
    {
        if loop_count > 10 {
            return Result::Err("loop_count limit");
        }
        let mut step = StepComputations::default();
        step.sqrt_price_start_x64 = state.sqrt_price_x64;
        // save the bitmap, and the tick account if it is initialized
        let mut next_initialized_tick = if let Some(tick_state) = tick_array_current
            .next_initialized_tick(state.tick, pool_state.tick_spacing, zero_for_one)
            .unwrap()
        {
            Box::new(*tick_state)
        } else {
            if !tick_match_current_tick_array {
                tick_match_current_tick_array = true;
                Box::new(
                    *tick_array_current
                        .first_initialized_tick(zero_for_one)
                        .unwrap(),
                )
            } else {
                Box::new(TickState::default())
            }
        };
        if !next_initialized_tick.is_initialized() {
            let current_valid_tick_array_start_index = pool_state
                .next_initialized_tick_array_start_index(
                    &Some(*tickarray_bitmap_extension),
                    current_valid_tick_array_start_index,
                    zero_for_one,
                )
                .unwrap();
            tick_array_current = tick_arrays.pop_front().unwrap();
            if current_valid_tick_array_start_index.is_none() {
                return Result::Err("tick array start tick index out of range limit");
            }
            if tick_array_current.start_tick_index != current_valid_tick_array_start_index.unwrap()
            {
                return Result::Err("tick array start tick index does not match");
            }
            tick_array_start_index_vec.push_back(tick_array_current.start_tick_index);
            let mut first_initialized_tick = tick_array_current
                .first_initialized_tick(zero_for_one)
                .unwrap();

            next_initialized_tick = Box::new(*first_initialized_tick.deref_mut());
        }
        step.tick_next = next_initialized_tick.tick;
        step.initialized = next_initialized_tick.is_initialized();
        if step.tick_next < MIN_TICK {
            step.tick_next = MIN_TICK;
        } else if step.tick_next > MAX_TICK {
            step.tick_next = MAX_TICK;
        }

        step.sqrt_price_next_x64 = tick_math::get_sqrt_price_at_tick(step.tick_next).unwrap();

        let target_price = if (zero_for_one && step.sqrt_price_next_x64 < sqrt_price_limit_x64)
            || (!zero_for_one && step.sqrt_price_next_x64 > sqrt_price_limit_x64)
        {
            sqrt_price_limit_x64
        } else {
            step.sqrt_price_next_x64
        };
        let swap_step = swap_math::compute_swap(
            state.sqrt_price_x64,
            target_price,
            state.liquidity,
            state.amount_specified_remaining,
            fee,
            is_base_input,
            zero_for_one,
            pool_state.is_fee_on_input(zero_for_one),
        )
        .unwrap();
        state.sqrt_price_x64 = swap_step.sqrt_price_next_x64;
        step.amount_in = swap_step.amount_in;
        step.amount_out = swap_step.amount_out;
        step.fee_amount = swap_step.fee_amount;

        if is_base_input {
            state.amount_specified_remaining = state
                .amount_specified_remaining
                .checked_sub(step.amount_in + step.fee_amount)
                .unwrap();
            state.amount_calculated = state
                .amount_calculated
                .checked_add(step.amount_out)
                .unwrap();
        } else {
            state.amount_specified_remaining = state
                .amount_specified_remaining
                .checked_sub(step.amount_out)
                .unwrap();
            state.amount_calculated = state
                .amount_calculated
                .checked_add(step.amount_in + step.fee_amount)
                .unwrap();
        }

        if state.sqrt_price_x64 == step.sqrt_price_next_x64 {
            // if the tick is initialized, run the tick transition
            if step.initialized {
                let mut liquidity_net = next_initialized_tick.liquidity_net;
                if zero_for_one {
                    liquidity_net = liquidity_net.neg();
                }
                state.liquidity =
                    liquidity_math::add_delta(state.liquidity, liquidity_net).unwrap();
            }

            state.tick = if zero_for_one {
                step.tick_next - 1
            } else {
                step.tick_next
            };
        } else if state.sqrt_price_x64 != step.sqrt_price_start_x64 {
            // recompute unless we're on a lower tick boundary (i.e. already transitioned ticks), and haven't moved
            state.tick = tick_math::get_tick_at_sqrt_price(state.sqrt_price_x64).unwrap();
        }
        loop_count += 1;
    }

    Ok((state.amount_calculated, tick_array_start_index_vec))
}


/// Result of [`compute_swap`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwapOut {
    /// Amount calculated (output for base input, input for base output).
    pub amount: u64,
    /// Curve input summed over every step. The swap fee is not included.
    pub amount_in: u64,
    /// Curve output summed over every step.
    pub amount_out: u64,
    /// sqrt price where the swap stopped.
    pub sqrt_price_x64: u128,
    /// Liquidity in range where the swap stopped.
    pub liquidity: u128,
    /// Current tick where the swap stopped.
    pub tick: i32,
    /// The swap stopped before reaching `sqrt_price_limit_x64` (and before the
    /// amount was used up) because:
    /// - more than 10 initialized ticks would be crossed (loop limit), or
    /// - no initialized tick array is left in the swap direction (the pool's
    ///   liquidity ends), or
    /// - the next initialized tick array is not among `tick_arrays` (outside
    ///   the fetched window).
    ///
    /// The other fields are the exact state at that point: `amount` is what a
    /// swap to `sqrt_price_x64` gives. Callers building price levels should
    /// keep this level and stop walking further in this direction.
    pub ended: bool,
}

/// Simulates a swap over the given tick arrays.
///
/// Unlike the program's swap, reaching the 10-crossing loop limit, the end of
/// the pool's liquidity, or the edge of the fetched tick arrays is not an
/// error: the state reached is returned with `ended: true`.
///
/// If the tick array containing the current tick is not held (the current
/// tick sits in a gap of uninitialized tick arrays), the swap starts from the
/// first initialized tick array in the swap direction, as the program does.
pub fn compute_swap(
    current_sqrt_price_x64: u128,
    current_liquidity: u128,
    zero_for_one: bool,
    is_base_input: bool,
    trade_fee_rate: u32,
    amount_specified: u64,
    current_vaild_tick_array_start_index: i32,
    sqrt_price_limit_x64: u128,
    pool_state: &raydium_clmm::states::PoolState,
    tickarray_bitmap_extension: &raydium_clmm::states::TickArrayBitmapExtension,
    tick_arrays: &mut VecDeque<raydium_clmm::states::TickArrayState>,
) -> Result<SwapOut, &'static str> {
    if amount_specified == 0 {
        return Err("amountSpecified must not be 0");
    }

    let pool_tick_current = pool_state.tick_current;
    let pool_tick_spacing = pool_state.tick_spacing;
    let tick_array_span = raydium_clmm::states::TICK_ARRAY_SIZE * i32::from(pool_tick_spacing);
    let bitmap_extension = Some(*tickarray_bitmap_extension);

    let sqrt_price_limit_x64 = if sqrt_price_limit_x64 == 0 {
        if zero_for_one {
            tick_math::MIN_SQRT_PRICE_X64 + 1
        } else {
            tick_math::MAX_SQRT_PRICE_X64 - 1
        }
    } else {
        sqrt_price_limit_x64
    };

    if zero_for_one {
        if sqrt_price_limit_x64 < tick_math::MIN_SQRT_PRICE_X64 {
            return Err("sqrt_price_limit_x64 must greater than MIN_SQRT_PRICE_X64");
        }
        if sqrt_price_limit_x64 >= current_sqrt_price_x64 {
            return Err("sqrt_price_limit_x64 must smaller than current");
        }
    } else {
        if sqrt_price_limit_x64 > tick_math::MAX_SQRT_PRICE_X64 {
            return Err("sqrt_price_limit_x64 must smaller than MAX_SQRT_PRICE_X64");
        }
        if sqrt_price_limit_x64 <= current_sqrt_price_x64 {
            return Err("sqrt_price_limit_x64 must greater than current");
        }
    }

    let mut state = SwapState {
        amount_specified_remaining: amount_specified,
        amount_calculated: 0,
        sqrt_price_x64: current_sqrt_price_x64,
        tick: pool_tick_current,
        liquidity: current_liquidity,
    };
    let mut amount_in = 0u64;
    let mut amount_out = 0u64;

    // The swap stopped early with the state reached so far.
    let ended = |state: &SwapState, amount_in: u64, amount_out: u64| SwapOut {
        amount: state.amount_calculated,
        amount_in,
        amount_out,
        sqrt_price_x64: state.sqrt_price_x64,
        liquidity: state.liquidity,
        tick: state.tick,
        ended: true,
    };

    let find_array = |tick_arrays: &VecDeque<raydium_clmm::states::TickArrayState>, start: i32| {
        tick_arrays
            .iter()
            .position(|tick_array| tick_array.start_tick_index == start)
    };

    let mut current_valid_tick_array_start_index = current_vaild_tick_array_start_index;
    // Whether the current tick lies inside the tick array being walked. False
    // only when the walk starts from an initialized array ahead of the current
    // tick (see below): that array's first initialized tick is the next one.
    let mut in_start_array = true;
    let mut tick_array_index = match find_array(&*tick_arrays, current_valid_tick_array_start_index) {
        Some(index) => index,
        None => {
            // The tick array holding the current tick is not held: the price
            // sits in a gap of uninitialized tick arrays (e.g. a previous
            // level ended there). Continue from the closest initialized tick
            // array at or beyond it in the swap direction. The search starts
            // from the neighbouring array on the other side, so that array
            // itself is a candidate.
            let search_from = if zero_for_one {
                current_valid_tick_array_start_index + tick_array_span
            } else {
                current_valid_tick_array_start_index - tick_array_span
            };
            let first_start_index = pool_state
                .next_initialized_tick_array_start_index(&bitmap_extension, search_from, zero_for_one)
                .map_err(|_| "failed to get next tick array start index")?;
            match first_start_index.and_then(|start| {
                (start != current_valid_tick_array_start_index)
                    .then(|| find_array(&*tick_arrays, start).map(|index| (start, index)))
                    .flatten()
            }) {
                Some((start, index)) => {
                    in_start_array = false;
                    current_valid_tick_array_start_index = start;
                    index
                }
                // No initialized tick array left in this direction (no
                // liquidity), or the one needed is not held: nothing to swap.
                None => return Ok(ended(&state, amount_in, amount_out)),
            }
        }
    };

    let mut at_window_edge = false;
    let mut loop_count = 0;
    while state.amount_specified_remaining != 0
        && state.sqrt_price_x64 != sqrt_price_limit_x64
        && state.tick < tick_math::MAX_TICK
        && state.tick > tick_math::MIN_TICK
    {
        if loop_count > 10 {
            // Crossing limit: the state so far is exact, the rest of the way
            // to the price limit is not walked.
            return Ok(ended(&state, amount_in, amount_out));
        }

        let mut step = StepComputations::default();
        step.sqrt_price_start_x64 = state.sqrt_price_x64;

        let mut next_initialized_tick = if let Some(tick_state) = tick_arrays[tick_array_index]
            .next_initialized_tick(state.tick, pool_tick_spacing, zero_for_one)
            .map_err(|_| "failed to get next initialized tick")?
        {
            Box::new(*tick_state)
        } else {
            Box::new(raydium_clmm::states::TickState::default())
        };

        if !next_initialized_tick.is_initialized() && !in_start_array {
            // Started in an initialized tick array ahead of the current tick:
            // its first initialized tick is the next one.
            in_start_array = true;
            let first_initialized_tick = *tick_arrays[tick_array_index]
                .first_initialized_tick(zero_for_one)
                .map_err(|_| "failed to get first initialized tick")?;
            next_initialized_tick = Box::new(first_initialized_tick);
        }

        if !next_initialized_tick.is_initialized() {
            let next_tick_array_start_index = pool_state
                .next_initialized_tick_array_start_index(
                    &bitmap_extension,
                    current_valid_tick_array_start_index,
                    zero_for_one,
                )
                .map_err(|_| "failed to get next tick array start index")?;

            let Some(next_tick_array_start_index) = next_tick_array_start_index else {
                // No initialized tick array left in this direction: the pool's
                // liquidity ends here. What was swapped so far is all there is.
                return Ok(ended(&state, amount_in, amount_out));
            };

            match find_array(&*tick_arrays, next_tick_array_start_index) {
                Some(index) => {
                    current_valid_tick_array_start_index = next_tick_array_start_index;
                    tick_array_index = index;
                    let first_initialized_tick = *tick_arrays[tick_array_index]
                        .first_initialized_tick(zero_for_one)
                        .map_err(|_| "failed to get first initialized tick")?;
                    next_initialized_tick = Box::new(first_initialized_tick);
                }
                None => {
                    // The next initialized tick array is not held (outside the
                    // fetched window). No tick is initialized between here and
                    // that array, so swap at the current liquidity up to its
                    // edge, then stop. Going down, the edge is the array's top
                    // (start + span, its ticks are below); going up, its start
                    // (not crossed).
                    next_initialized_tick = Box::new(raydium_clmm::states::TickState {
                        tick: if zero_for_one {
                            next_tick_array_start_index + tick_array_span
                        } else {
                            next_tick_array_start_index
                        },
                        ..Default::default()
                    });
                    at_window_edge = true;
                }
            }
        }

        step.tick_next = next_initialized_tick.tick;
        step.initialized = next_initialized_tick.is_initialized();
        if step.tick_next < tick_math::MIN_TICK {
            step.tick_next = tick_math::MIN_TICK;
        } else if step.tick_next > tick_math::MAX_TICK {
            step.tick_next = tick_math::MAX_TICK;
        }

        step.sqrt_price_next_x64 = tick_math::get_sqrt_price_at_tick(step.tick_next)
            .map_err(|_| "failed to get sqrt price at tick")?;

        let target_price = if (zero_for_one && step.sqrt_price_next_x64 < sqrt_price_limit_x64)
            || (!zero_for_one && step.sqrt_price_next_x64 > sqrt_price_limit_x64)
        {
            sqrt_price_limit_x64
        } else {
            step.sqrt_price_next_x64
        };

        let swap_step = raydium_clmm::libraries::swap_math::compute_swap(
            state.sqrt_price_x64,
            target_price,
            state.liquidity,
            state.amount_specified_remaining,
            trade_fee_rate,
            is_base_input,
            zero_for_one,
            pool_state.is_fee_on_input(zero_for_one),
        )
        .map_err(|_| "swap step calculate overflow")?;

        state.sqrt_price_x64 = swap_step.sqrt_price_next_x64;
        step.amount_in = swap_step.amount_in;
        step.amount_out = swap_step.amount_out;
        step.fee_amount = swap_step.fee_amount;
        amount_in = amount_in
            .checked_add(step.amount_in)
            .ok_or("amount_in overflow")?;
        amount_out = amount_out
            .checked_add(step.amount_out)
            .ok_or("amount_out overflow")?;

        if is_base_input {
            state.amount_specified_remaining = state
                .amount_specified_remaining
                .checked_sub(step.amount_in + step.fee_amount)
                .ok_or("amount_specified_remaining underflow")?;
            state.amount_calculated = state
                .amount_calculated
                .checked_add(step.amount_out)
                .ok_or("amount_calculated overflow")?;
        } else {
            state.amount_specified_remaining = state
                .amount_specified_remaining
                .checked_sub(step.amount_out)
                .ok_or("amount_specified_remaining underflow")?;
            state.amount_calculated = state
                .amount_calculated
                .checked_add(step.amount_in + step.fee_amount)
                .ok_or("amount_calculated overflow")?;
        }

        if state.sqrt_price_x64 == step.sqrt_price_next_x64 {
            if step.initialized {
                let mut liquidity_net = next_initialized_tick.liquidity_net;
                if zero_for_one {
                    liquidity_net = liquidity_net.neg();
                }
                state.liquidity = liquidity_math::add_delta(state.liquidity, liquidity_net)
                    .map_err(|_| "liquidity delta overflow")?;
            }

            state.tick = if zero_for_one {
                step.tick_next - 1
            } else {
                step.tick_next
            };
        } else if state.sqrt_price_x64 != step.sqrt_price_start_x64 {
            state.tick = tick_math::get_tick_at_sqrt_price(state.sqrt_price_x64)
                .map_err(|_| "failed to get tick at sqrt price")?;
        }

        // Reached the edge of the held tick arrays before the price limit.
        if at_window_edge
            && state.sqrt_price_x64 == step.sqrt_price_next_x64
            && state.sqrt_price_x64 != sqrt_price_limit_x64
        {
            return Ok(ended(&state, amount_in, amount_out));
        }

        loop_count += 1;
    }

    Ok(SwapOut {
        amount: state.amount_calculated,
        amount_in,
        amount_out,
        sqrt_price_x64: state.sqrt_price_x64,
        liquidity: state.liquidity,
        tick: state.tick,
        ended: false,
    })
}
